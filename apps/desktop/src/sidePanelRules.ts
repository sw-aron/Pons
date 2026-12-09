// The rules behind sidePanel.tsx and the sidebar's computer labels.

export interface PanelSize {
  initial: number;
  min: number;
  max: number;
  /** Dragged narrower than this, a panel that can hide does. */
  hideBelow: number;
}

export const clampWidth = (width: number, { min, max }: PanelSize) => Math.round(Math.min(max, Math.max(min, width)));

export const dragTo = (width: number, size: PanelSize, canHide: boolean): number | "hide" =>
  canHide && width < size.hideBelow ? "hide" : clampWidth(width, size);

/** A computer's name without its owner's, as macOS gives it: "Sam’s Mac mini" is "Mac mini". */
export const shortMachineName = (name: string) => name.replace(/^\S+(?: \S+)?[’']s (?=\S)/, "");
