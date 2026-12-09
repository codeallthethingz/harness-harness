// The copy icon, which turns to a tick once the text is on the clipboard.
export function CopyIcon({ done }: { done: boolean }) {
  return (
    <svg viewBox="0 0 12 12" width="12" height="12" fill="none" stroke="currentColor" strokeWidth="1.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden>
      {done ? (
        <path d="M2 6.5l2.5 2.5L10 3" />
      ) : (
        <>
          <rect x="4" y="4" width="6.5" height="6.5" rx="1.2" />
          <path d="M8 4V2.7C8 2.3 7.7 2 7.3 2H2.7C2.3 2 2 2.3 2 2.7v4.6c0 .4.3.7.7.7H4" />
        </>
      )}
    </svg>
  );
}
