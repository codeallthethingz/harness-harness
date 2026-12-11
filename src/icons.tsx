import { type ReactNode } from "react";

// 12px line icons drawn in the icon colour (--icon): a panel group's type on its heading, or, with a `label`
// (read out and shown on hover), what a pull request row says about you.
function Icon({ children, label }: { children: ReactNode; label?: string }) {
  return (
    <svg
      className="icon"
      viewBox="0 0 12 12"
      width="12"
      height="12"
      role={label ? "img" : undefined}
      aria-label={label}
      aria-hidden={label ? undefined : "true"}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      {label && <title>{label}</title>}
      {children}
    </svg>
  );
}

const PauseIcon = () => (
  <Icon>
    <path d="M4 2.5v7M8 2.5v7" />
  </Icon>
);

const PlayIcon = () => (
  <Icon>
    <path d="M3.5 2.2v7.6L9.5 6z" />
  </Icon>
);

const ReviewIcon = () => (
  <Icon label="You are a reviewer">
    <circle cx="5" cy="5" r="3.2" />
    <path d="M7.4 7.4 10.5 10.5" />
  </Icon>
);

const CommentIcon = () => (
  <Icon label="You have commented">
    <path d="M1.5 2.5h9v5.5H6l-2.5 2v-2h-2z" />
  </Icon>
);

const AgentIcon = ({ label }: { label?: string }) => (
  <Icon label={label}>
    <rect x="2" y="4" width="8" height="6" rx="1.5" />
    <path d="M6 4V2" />
    <circle cx="4.5" cy="7" r="0.5" />
    <circle cx="7.5" cy="7" r="0.5" />
  </Icon>
);

const ConversationIcon = () => (
  <Icon label="Chat">
    <path d="M1.5 2.5h9v5.5H6l-2.5 2v-2h-2z" />
  </Icon>
);

const QrIcon = () => (
  <Icon>
    <path d="M1.5 1.5h3v3h-3zM7.5 1.5h3v3h-3zM1.5 7.5h3v3h-3zM7.5 7.5h1M10 7.5v1M7.5 10h3" />
  </Icon>
);

const TreeIcon = () => (
  <Icon>
    <path d="M1.5 3h3l1 1.2h5v5.3h-9z" />
  </Icon>
);

// A book: a context is reference material, not a working folder.
const ContextIcon = () => (
  <Icon>
    <path d="M2.5 10V2.5a1 1 0 0 1 1-1h6v8h-6a1 1 0 0 0 0 2h6" />
  </Icon>
);

const TrashIcon = () => (
  <Icon>
    <path d="M2 3h8M5 3V2h2v1M3 3l.5 7h5L9 3M5 5v3M7 5v3" />
  </Icon>
);

const PullIcon = () => (
  <Icon>
    <circle cx="3" cy="2.5" r="1.2" />
    <circle cx="3" cy="9.5" r="1.2" />
    <circle cx="9" cy="9.5" r="1.2" />
    <path d="M3 3.7v4.6M9 8.3V5a1.5 1.5 0 0 0-1.5-1.5H5.5M7 2 5.5 3.5 7 5" />
  </Icon>
);

const FileIcon = () => (
  <Icon>
    <path d="M3 1.5h4l2.5 2.5v6.5h-6.5zM7 1.5V4h2.5" />
  </Icon>
);

const ArtifactIcon = () => (
  <Icon>
    <rect x="1.5" y="2" width="9" height="8" rx="1" />
    <path d="M1.5 4.5h9M6 6v2.6M4.7 7.3h2.6" />
  </Icon>
);

// The GitHub mark is a filled shape drawn on a 16px grid, so it overrides the line style and scales down.
const GitHubIcon = () => (
  <Icon>
    <path
      transform="scale(.75)"
      fill="currentColor"
      stroke="none"
      d="M8 0c4.42 0 8 3.58 8 8a8.013 8.013 0 0 1-5.45 7.59c-.4.08-.55-.17-.55-.38 0-.27.01-1.13.01-2.2 0-.75-.25-1.23-.54-1.48 1.78-.2 3.65-.88 3.65-3.95 0-.88-.31-1.59-.82-2.15.08-.2.36-1.02-.08-2.12 0 0-.67-.22-2.2.82-.64-.18-1.32-.27-2-.27-.68 0-1.36.09-2 .27-1.53-1.03-2.2-.82-2.2-.82-.44 1.1-.16 1.92-.08 2.12-.51.56-.82 1.28-.82 2.15 0 3.06 1.86 3.75 3.64 3.95-.23.2-.44.55-.51 1.07-.46.21-1.61.55-2.33-.66-.15-.24-.6-.83-1.23-.82-.67.01-.27.38.01.53.34.19.73.9.82 1.13.16.45.68 1.31 2.69.94 0 .67.01 1.3.01 1.49 0 .21-.15.45-.55.38A7.995 7.995 0 0 1 0 8c0-4.42 3.58-8 8-8Z"
    />
  </Icon>
);

const ExternalIcon = () => (
  <Icon>
    <path d="M5 2H2v8h8V7M7 2h3v3M10 2 5.5 6.5" />
  </Icon>
);

const ImageIcon = () => (
  <Icon>
    <rect x="1.5" y="2" width="9" height="8" rx="1" />
    <circle cx="4.2" cy="4.7" r="0.9" />
    <path d="m1.5 9 3-3 2 2 1.5-1.5 2.5 2.5" />
  </Icon>
);

const PlusIcon = () => (
  <Icon>
    <path d="M6 2v8M2 6h8" />
  </Icon>
);

const TalkIcon = () => (
  <Icon>
    <path d="M1.5 2.5h9v5.5H6l-2.5 2v-2h-2z" />
  </Icon>
);

const QueueIcon = () => (
  <Icon>
    <path d="M2 3h8M2 6h8M2 9h5" />
  </Icon>
);

const ListIcon = () => (
  <Icon>
    <path d="M2 3h8M2 6h8M2 9h8" />
  </Icon>
);

const GridIcon = () => (
  <Icon>
    <rect x="1.5" y="1.5" width="3.5" height="3.5" rx="0.5" />
    <rect x="7" y="1.5" width="3.5" height="3.5" rx="0.5" />
    <rect x="1.5" y="7" width="3.5" height="3.5" rx="0.5" />
    <rect x="7" y="7" width="3.5" height="3.5" rx="0.5" />
  </Icon>
);

const ArchiveIcon = () => (
  <Icon>
    <rect x="1" y="1.5" width="10" height="3" rx="0.5" />
    <path d="M2 4.5v6h8v-6M4.5 7h3" />
  </Icon>
);

const BranchIcon = () => (
  <Icon>
    <circle cx="3" cy="2.5" r="1.2" />
    <circle cx="3" cy="9.5" r="1.2" />
    <circle cx="9" cy="3.5" r="1.2" />
    <path d="M3 3.7v4.6M9 4.7c0 2.3-6 1.8-6 3.6" />
  </Icon>
);

export { AgentIcon, ArchiveIcon, ArtifactIcon, BranchIcon, CommentIcon, ContextIcon, ConversationIcon, ExternalIcon, FileIcon, GitHubIcon, GridIcon, Icon, ImageIcon, ListIcon, PauseIcon, PlayIcon, PlusIcon, PullIcon, QrIcon, QueueIcon, ReviewIcon, TalkIcon, TrashIcon, TreeIcon };
