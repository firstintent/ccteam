// Shared clipboard helper for every 「复制」 button in the SPA.
//
// The daemon is often served over plain http:// on a remote IP (not https /
// not localhost), where `navigator.clipboard` is undefined (non-secure
// context). Callers therefore must NOT use the async Clipboard API directly —
// go through [`copyText`], which falls back to a temporary off-screen
// <textarea> + `document.execCommand("copy")`.

/**
 * Copy `text` to the clipboard. Tries the async Clipboard API first, then the
 * legacy `execCommand` path. Resolves `true` on success — callers should show
 * visible feedback on `false` (never fail silently: the user just sees a dead
 * button).
 *
 * Text that still has to be fetched is passed as the promise itself: Safari
 * accepts a clipboard write only while the tap is being handled, so the write
 * must start before the text arrives. Rejects only when that promise does.
 */
export async function copyText(text: string | Promise<string>): Promise<boolean> {
  if (typeof navigator !== "undefined" && navigator.clipboard) {
    try {
      if (typeof text !== "string" && typeof ClipboardItem !== "undefined") {
        const blob = text.then((t) => new Blob([t], { type: "text/plain" }));
        await navigator.clipboard.write([new ClipboardItem({ "text/plain": blob })]);
      } else {
        await navigator.clipboard.writeText(await text);
      }
      return true;
    } catch {
      // Permission denied / non-secure quirk — fall through to the legacy path.
    }
  }
  return legacyCopy(await text);
}

/**
 * Legacy clipboard copy via a temporary off-screen <textarea> +
 * `document.execCommand("copy")`. Returns `true` on success.
 */
export function legacyCopy(text: string): boolean {
  if (typeof document === "undefined") return false;
  const ta = document.createElement("textarea");
  ta.value = text;
  // Keep it off-screen and unfocusable visually, but still selectable.
  ta.setAttribute("readonly", "");
  ta.style.position = "fixed";
  ta.style.top = "-9999px";
  ta.style.left = "-9999px";
  ta.style.opacity = "0";
  document.body.appendChild(ta);
  try {
    ta.select();
    ta.setSelectionRange(0, text.length); // iOS / mobile Safari
    return document.execCommand("copy");
  } catch {
    return false;
  } finally {
    document.body.removeChild(ta);
  }
}
