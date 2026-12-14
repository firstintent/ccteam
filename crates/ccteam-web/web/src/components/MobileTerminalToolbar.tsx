// The key strip under a project terminal on touch devices (#251): the keys a
// soft keyboard lacks — arrows (hold to repeat, drag sideways for ←/→), Tab,
// Esc, a sticky Ctrl for the next typed key, ^C, and paste. Every key goes to
// the shell through the terminal store's input path, so a refused send shows
// "input not accepted" exactly like typed input.

import { useCallback, useState } from "react";

import { useLongPressDrag, type DragAxis } from "../hooks/useLongPressDrag";
import { makeT, type Lang } from "../lib/i18n";
import { toastBus } from "../lib/toastBus";

const CLIPBOARD_TEXT_TYPES = ["text/plain", "text/uri-list", "text/html"] as const;

// Normalize clipboard payloads to plain text: "Copy link" buttons often write
// text/uri-list only, which a plain-text read would see as empty.
function normalizeClipboardData(type: string, raw: string): string {
  if (type === "text/uri-list") {
    return raw
      .split(/\r?\n/)
      .filter((line) => line && !line.startsWith("#"))
      .join("\n");
  }
  if (type === "text/html") {
    const doc = new DOMParser().parseFromString(raw, "text/html");
    const href = doc.querySelector("a[href]")?.getAttribute("href");
    if (href) return href;
    return doc.body?.textContent?.trim() ?? "";
  }
  return raw;
}

function extractClipboardText(data: DataTransfer | null): string {
  if (!data) return "";
  for (const type of CLIPBOARD_TEXT_TYPES) {
    const raw = data.getData(type);
    if (raw) {
      const text = normalizeClipboardData(type, raw);
      if (text) return text;
    }
  }
  return "";
}

/** Paste `text` the way a real paste would: through the terminal input's
 *  own paste handling, so bracketed-paste mode wraps it for the shell. */
function pasteInto(input: HTMLTextAreaElement | null, text: string, fallback: (data: string) => void): void {
  if (!input || typeof DataTransfer === "undefined") {
    fallback(text);
    return;
  }
  const data = new DataTransfer();
  data.setData("text/plain", text);
  input.dispatchEvent(new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }));
}

/** Paste the clipboard without moving focus (so the soft keyboard stays as
 *  it is): the async Clipboard API, else a native paste into the terminal's
 *  own input. Resolves whether anything was pasted. */
async function pasteClipboard(input: HTMLTextAreaElement | null, fallback: (data: string) => void): Promise<boolean> {
  if (window.isSecureContext) {
    try {
      let text = "";
      if (navigator.clipboard?.read) {
        outer: for (const item of await navigator.clipboard.read()) {
          for (const type of CLIPBOARD_TEXT_TYPES) {
            if (!item.types.includes(type)) continue;
            text = normalizeClipboardData(type, await (await item.getType(type)).text());
            if (text) break outer;
          }
        }
      } else if (navigator.clipboard?.readText) {
        text = await navigator.clipboard.readText();
      }
      if (text) {
        pasteInto(input, text, fallback);
        return true;
      }
    } catch {
      // Permission denied / no user activation: try a native paste.
    }
  }
  if (!input) return false;
  // A native paste event reaches the terminal's own handler, which sends it.
  let pasted = false;
  const onPaste = (event: ClipboardEvent) => {
    pasted = extractClipboardText(event.clipboardData) !== "";
  };
  input.addEventListener("paste", onPaste, { once: true, capture: true });
  const readOnly = input.readOnly;
  // Read-only so focusing it for the paste does not pop the keyboard.
  input.readOnly = true;
  try {
    input.focus({ preventScroll: true });
    document.execCommand("paste");
  } catch {
    // Unsupported: reported by the caller.
  } finally {
    input.readOnly = readOnly;
    input.removeEventListener("paste", onPaste, { capture: true });
  }
  return pasted;
}

interface Props {
  lang: Lang;
  /** Send to the shell (the store's input path). */
  sendData: (data: string) => void;
  focusTerminal: () => void;
  /** The terminal's hidden text input (paste fallback). */
  terminalInput: () => HTMLTextAreaElement | null;
  /** Padding that lifts the strip above an iOS Safari keyboard. */
  keyboardHeight: number;
  ctrlActive: boolean;
  onCtrlToggle: () => void;
}

const ARROW_UP = "\x1b[A";
const ARROW_DOWN = "\x1b[B";
const ARROW_LEFT = "\x1b[D";
const ARROW_RIGHT = "\x1b[C";

export function MobileTerminalToolbar({
  lang,
  sendData,
  focusTerminal,
  terminalInput,
  keyboardHeight,
  ctrlActive,
  onCtrlToggle,
}: Props) {
  const t = makeT(lang);
  const [upAxis, setUpAxis] = useState<DragAxis>("vertical");
  const [downAxis, setDownAxis] = useState<DragAxis>("vertical");

  const haptic = useCallback(() => {
    navigator.vibrate?.(10);
  }, []);

  const send = useCallback(
    (data: string) => {
      haptic();
      sendData(data);
      focusTerminal();
    },
    [sendData, focusTerminal, haptic],
  );

  const upHandlers = useLongPressDrag({
    onRepeat: () => sendData(ARROW_UP),
    onHorizontal: (dir) => sendData(dir === "left" ? ARROW_LEFT : ARROW_RIGHT),
    onAxisChange: setUpAxis,
  });
  const downHandlers = useLongPressDrag({
    onRepeat: () => sendData(ARROW_DOWN),
    onHorizontal: (dir) => sendData(dir === "left" ? ARROW_LEFT : ARROW_RIGHT),
    onAxisChange: setDownAxis,
  });

  const arrowHint = (axis: DragAxis) =>
    axis !== "vertical" ? (
      <span aria-hidden="true" className="term-key-hint">
        ←→
      </span>
    ) : null;

  return (
    <div
      className="term-keys"
      role="toolbar"
      aria-label={t("termKeys")}
      data-testid="terminal-keys"
      style={{ paddingBottom: keyboardHeight > 0 ? keyboardHeight : undefined }}
      // A tap must not take focus from the terminal input: blurring it would
      // close the soft keyboard. onClick still fires.
      onMouseDown={(event) => event.preventDefault()}
    >
      <button type="button" aria-label="Arrow up" {...upHandlers}>
        {"↑"}
        {arrowHint(upAxis)}
      </button>
      <button type="button" aria-label="Arrow down" {...downHandlers}>
        {"↓"}
        {arrowHint(downAxis)}
      </button>
      <button type="button" aria-label="Tab" onClick={() => send("\t")}>
        Tab
      </button>
      <button type="button" aria-label="Escape" onClick={() => send("\x1b")}>
        Esc
      </button>
      <button
        type="button"
        aria-label="Ctrl"
        aria-pressed={ctrlActive}
        className={ctrlActive ? "on" : undefined}
        onClick={() => {
          haptic();
          onCtrlToggle();
          focusTerminal();
        }}
      >
        Ctrl
      </button>
      {/* The store clears a latched Ctrl on any key, this one included. */}
      <button type="button" aria-label="Ctrl+C" onClick={() => send("\x03")}>
        ^C
      </button>
      <button
        type="button"
        aria-label="Paste"
        onClick={async () => {
          haptic();
          if (await pasteClipboard(terminalInput(), sendData)) return;
          toastBus.handler?.error(window.isSecureContext ? t("termPasteFailed") : t("termPasteHttps"));
        }}
      >
        <svg
          width="14"
          height="14"
          viewBox="0 0 24 24"
          fill="none"
          stroke="currentColor"
          strokeWidth="2"
          strokeLinecap="round"
          strokeLinejoin="round"
          aria-hidden="true"
        >
          <rect x="9" y="2" width="6" height="4" rx="1" />
          <path d="M8 4H6a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V6a2 2 0 0 0-2-2h-2" />
        </svg>
      </button>
    </div>
  );
}
