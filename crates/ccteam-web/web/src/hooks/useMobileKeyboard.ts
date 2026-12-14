import { useEffect, useRef, useState } from "react";

// Touch-primary detection plus the soft keyboard's live occlusion, for the
// project terminal's key strip (#251). `isMobile` decides whether the strip
// renders; `keyboardHeight` is the padding that keeps the strip above the
// keyboard where the layout viewport does not shrink with it (iOS Safari).
// It is 0 where `innerHeight` already shrinks (iOS PWA, Android Chrome).
// The terminal grid itself follows the visual viewport through WTerm.
export function useMobileKeyboard() {
  const [isMobile, setIsMobile] = useState(
    () => typeof window !== "undefined" && !!window.matchMedia?.("(pointer: coarse)").matches,
  );
  const [keyboardHeight, setKeyboardHeight] = useState(0);
  const rafRef = useRef(0);
  // Largest viewport height seen: a big drop from it means a keyboard.
  const fullHeightRef = useRef(0);

  useEffect(() => {
    if (typeof window === "undefined" || !window.matchMedia) return;
    const mql = window.matchMedia("(pointer: coarse)");
    const onChange = () => setIsMobile(mql.matches);
    mql.addEventListener?.("change", onChange);
    return () => mql.removeEventListener?.("change", onChange);
  }, []);

  useEffect(() => {
    if (!isMobile) return;
    const vv = window.visualViewport;
    if (!vv) return;
    fullHeightRef.current = Math.max(window.innerHeight, vv.height);
    // The App root already pads the bottom safe area.
    const safeBottom =
      parseFloat(getComputedStyle(document.documentElement).getPropertyValue("--safe-area-bottom")) || 0;

    const measure = () => {
      if (vv.height > fullHeightRef.current - 50) fullHeightRef.current = Math.max(fullHeightRef.current, vv.height);
      const open = fullHeightRef.current - vv.height > 100;
      setKeyboardHeight(open ? Math.max(0, window.innerHeight - vv.height - safeBottom) : 0);
    };
    // The keyboard animates for ~300 ms without a viewport event per frame:
    // follow it for a few frames after each change.
    const follow = () => {
      cancelAnimationFrame(rafRef.current);
      let frames = 0;
      const tick = () => {
        measure();
        if (++frames < 20) rafRef.current = requestAnimationFrame(tick);
      };
      rafRef.current = requestAnimationFrame(tick);
    };
    const onFocusIn = (event: FocusEvent) => {
      const tag = (event.target as HTMLElement | null)?.tagName;
      if (tag === "INPUT" || tag === "TEXTAREA") follow();
    };
    const onOrientation = () => {
      fullHeightRef.current = 0;
      setTimeout(() => {
        fullHeightRef.current = Math.max(window.innerHeight, vv.height);
        measure();
      }, 500);
    };
    measure();
    vv.addEventListener("resize", follow);
    vv.addEventListener("scroll", follow);
    document.addEventListener("focusin", onFocusIn);
    window.addEventListener("orientationchange", onOrientation);
    return () => {
      cancelAnimationFrame(rafRef.current);
      vv.removeEventListener("resize", follow);
      vv.removeEventListener("scroll", follow);
      document.removeEventListener("focusin", onFocusIn);
      window.removeEventListener("orientationchange", onOrientation);
    };
  }, [isMobile]);

  return { isMobile, keyboardHeight };
}
