/**
 * A context menu drawn in the page.
 *
 * The webview's own menu offers Reload and Inspect Element, which mean
 * nothing to a person editing a chapter, and a native menu built in Rust for
 * each right-click would have to be told every item's meaning and answer
 * back through the shell. The choices here are the page's anyway: they come
 * from the words under the pointer, which only the page has laid out.
 */

import { useEffect, useLayoutEffect, useRef, useState } from "react";

export interface MenuItem {
  label: string;
  /** Shown ticked: the decision already made. */
  checked?: boolean;
  disabled?: boolean;
  run: () => void;
}

/** Items, with null for a line between groups. */
export type MenuEntries = (MenuItem | null)[];

export function ContextMenu({ x, y, entries, onClose }: { x: number; y: number; entries: MenuEntries; onClose: () => void }) {
  const box = useRef<HTMLDivElement>(null);
  const [at, setAt] = useState({ left: x, top: y });
  const [hot, setHot] = useState<number | null>(null);
  // The right button opens the menu under the pointer, and its release must
  // not choose whatever it lands on; a press held and dragged to an item,
  // the Mac's way, still chooses it.
  const opened = useRef(performance.now());

  // Kept inside the window: flipped up or left when it would run off.
  useLayoutEffect(() => {
    const r = box.current?.getBoundingClientRect();
    if (!r) return;
    const left = x + r.width > window.innerWidth - 4 ? Math.max(4, x - r.width) : x;
    const top = y + r.height > window.innerHeight - 4 ? Math.max(4, y - r.height) : y;
    setAt({ left, top });
  }, [x, y]);

  const choose = (item: MenuItem) => {
    onClose();
    item.run();
  };

  useEffect(() => {
    const away = (e: MouseEvent) => {
      const target = e.target instanceof Node ? e.target : null;
      // A press off the page (the window coming forward) is not a choice.
      if (!target || !document.body.contains(target) || target === document.body) return;
      if (!box.current?.contains(target)) onClose();
    };
    const usable = entries.flatMap((e, i) => (e && !e.disabled ? [i] : []));
    // Every key is the menu's while it is open: the editor's own (space
    // plays, ⌫ cuts, ⌘Z undoes) would act under it on what it was opened for.
    const key = (e: KeyboardEvent) => {
      e.preventDefault();
      e.stopPropagation();
      if (e.key === "Escape") onClose();
      else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
        const k = hot === null ? -1 : usable.indexOf(hot);
        const n = usable.length;
        const next = e.key === "ArrowDown" ? (k + 1) % n : (k - 1 + n) % n;
        setHot(usable[next] ?? null);
      } else if (e.key === "Enter" && hot !== null) {
        const item = entries[hot];
        if (item) choose(item);
      }
    };
    window.addEventListener("mousedown", away);
    window.addEventListener("keydown", key, true);
    window.addEventListener("blur", onClose);
    window.addEventListener("wheel", onClose, { passive: true });
    return () => {
      window.removeEventListener("mousedown", away);
      window.removeEventListener("keydown", key, true);
      window.removeEventListener("blur", onClose);
      window.removeEventListener("wheel", onClose);
    };
  });

  return (
    <div className="context-menu" ref={box} style={at} role="menu" onContextMenu={(e) => {
        e.preventDefault();
        e.stopPropagation();
      }}>
      {entries.map((item, i) =>
        item ? (
          <div
            key={i}
            role="menuitem"
            aria-disabled={item.disabled}
            className={`item ${item.disabled ? "disabled" : ""} ${hot === i ? "hot" : ""}`}
            onMouseEnter={() => setHot(item.disabled ? null : i)}
            onMouseLeave={() => setHot(null)}
            onMouseUp={(e) => {
              const context = e.button !== 0 || e.ctrlKey;
              if (item.disabled || (context && performance.now() - opened.current < 300)) return;
              choose(item);
            }}
          >
            <span className="tick">{item.checked ? "✓" : ""}</span>
            {item.label}
          </div>
        ) : (
          <div key={i} className="rule" role="separator" />
        ),
      )}
    </div>
  );
}
