import type { Send } from "./App";

/**
 * The way back to the chapter list. The chevron is drawn rather than typed:
 * a "‹" sits on the font's x-height, below the middle of a capitalised label,
 * and nudging the glyph by pixels would only hold for one font size.
 */
export function ChaptersButton({ send, disabled }: { send: Send; disabled?: boolean }) {
  return (
    <button className="aqua-button small back" disabled={disabled} onClick={() => send({ kind: "showChapters" })}>
      <svg width="5" height="9" viewBox="0 0 5 9" aria-hidden="true">
        <path d="M4.25 0.75 L1 4.5 L4.25 8.25" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" strokeLinejoin="round" />
      </svg>
      Chapters
    </button>
  );
}
