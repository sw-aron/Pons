// Small line icons drawn on one 16-unit grid so they share a size and
// center the same way. Default 14px; they take the text color.

interface IconProps {
  size?: number;
}

function Svg({ size = 14, children }: IconProps & { children: React.ReactNode }) {
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden
      style={{ display: "block", flex: "none" }}
    >
      {children}
    </svg>
  );
}

/** A fold triangle: points right when folded, down when open. */
export function FoldIcon({ folded, size = 14 }: IconProps & { folded: boolean }) {
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" aria-hidden style={{ display: "block", flex: "none" }}>
      <path
        d="M5.5 4 L11 8 L5.5 12 Z"
        fill="currentColor"
        style={{ transform: folded ? undefined : "rotate(90deg)", transformOrigin: "8px 8px", transition: "transform 120ms ease" }}
      />
    </svg>
  );
}

export function PlusIcon(props: IconProps) {
  return (
    <Svg {...props}>
      <path d="M8 3v10M3 8h10" />
    </Svg>
  );
}

/** A speech bubble: the general chat (L112). */
export function ChatIcon(props: IconProps) {
  return (
    <Svg {...props}>
      <path d="M4.5 3h7A1.5 1.5 0 0 1 13 4.5v5a1.5 1.5 0 0 1-1.5 1.5H7.5L5 13v-2h-.5A1.5 1.5 0 0 1 3 9.5v-5A1.5 1.5 0 0 1 4.5 3z" />
    </Svg>
  );
}

/** A fork in the road: decisions for the owner (L116). */
export function DecisionIcon(props: IconProps) {
  return (
    <Svg {...props}>
      <path d="M8 13.5V9.5L4 5.5M8 9.5l4-4M4 8.5v-3h3M12 8.5v-3H9" />
    </Svg>
  );
}

/** A window with a sidebar. */
export function SidebarIcon(props: IconProps) {
  return (
    <Svg {...props}>
      <rect x="2" y="3" width="12" height="10" rx="2" />
      <path d="M6 3v10" />
    </Svg>
  );
}

/** Collapse all: a box with a minus. */
export function CollapseAllIcon(props: IconProps) {
  return (
    <Svg {...props}>
      <rect x="2.5" y="2.5" width="11" height="11" rx="2" />
      <path d="M5.5 8h5" />
    </Svg>
  );
}

/** Expand all: a box with a plus. */
export function ExpandAllIcon(props: IconProps) {
  return (
    <Svg {...props}>
      <rect x="2.5" y="2.5" width="11" height="11" rx="2" />
      <path d="M5.5 8h5M8 5.5v5" />
    </Svg>
  );
}
