// Sent attachments in the transcript (#156): the message text with its
// reference tokens (`[Image #1]`, `[File #2: spec.pdf]`) as small links,
// the chips under it, and the preview they open (images in an overlay,
// other files shown in Finder). In a project on another computer (L117),
// images come from there and other files can't be opened.

import { Fragment, useCallback, useEffect, useState } from "react";
import { api, errorText, type ChatAttachment, type ChatAttachmentData } from "../api";
import { useRepoMachine } from "../machines";
import { ErrorBox, Spinner } from "../ui";
import { splitAttachmentTokens } from "../../../../packages/pons-client/src/attachmentRefs";
import { PaperclipIcon, size } from "./ChatComposer";

function isImage(a: ChatAttachment) {
  return a.mime.startsWith("image/");
}

/** Reads the message's attachment at an index from the computer that has it. */
export type ReadAttachment = (index: number) => Promise<ChatAttachmentData>;

/** Open an attachment: images in the preview overlay, files in Finder. */
function useOpener(repo: string, attachments: ChatAttachment[], read: ReadAttachment | undefined) {
  const machine = useRepoMachine(repo);
  const [open, setOpen] = useState<number | null>(null);
  const can = (a: ChatAttachment) => !machine || (isImage(a) && !!read);
  const show = (i: number) => {
    const a = attachments[i];
    if (!a || !can(a)) return;
    if (isImage(a)) setOpen(i);
    else void api.reveal(repo, a.path);
  };
  const tip = (a: ChatAttachment, label: string) => (can(a) ? label : `${a.name} is on ${machine!.name}`);
  const close = useCallback(() => setOpen(null), []);
  const a = open === null ? undefined : attachments[open];
  const overlay = a && open !== null ? (
    <AttachmentPreview repo={repo} attachment={a} here={!machine} onClose={close}
      load={async () => {
        if (!machine) return api.attachmentPreview(repo, a.path);
        const d = await read!(open);
        return `data:${d.mime};base64,${d.data}`;
      }} />
  ) : null;
  return { show, can, tip, overlay };
}

/** A user message: its text with tokens as links, then its attachment chips. */
export function UserMessage({ repo, text, attachments, read }: {
  repo: string; text: string; attachments: ChatAttachment[]; read?: ReadAttachment;
}) {
  const { show, can, tip, overlay } = useOpener(repo, attachments, read);
  return (
    <>
      {text && (
        <div className="chat-bubble selectable">
          {splitAttachmentTokens(text).map((part, i) => {
            if (typeof part === "string") return <Fragment key={i}>{part}</Fragment>;
            const a = attachments[part.n - 1];
            if (!a) return <Fragment key={i}>{part.token}</Fragment>;
            return (
              <button key={i} type="button" className="attachment-ref" disabled={!can(a)}
                title={tip(a, isImage(a) ? `Preview ${a.name}` : `Show ${a.name} in Finder`)}
                onClick={() => show(part.n - 1)}>
                {part.token.slice(1, -1)}
              </button>
            );
          })}
        </div>
      )}
      {attachments.length > 0 && (
        <div className="chat-attachments">
          {attachments.map((a, i) => (
            <button key={a.path} type="button" className="attachment-chip" disabled={!can(a)} title={tip(a, a.path)} onClick={() => show(i)}>
              <PaperclipIcon size={12} />
              <span className="faint mono">#{i + 1}</span>
              <span className="ellipsis">{a.name}</span>
              <span className="faint">{size(a.size)}</span>
            </button>
          ))}
        </div>
      )}
      {overlay}
    </>
  );
}

function AttachmentPreview({ repo, attachment: a, here, load, onClose }: {
  repo: string; attachment: ChatAttachment; here: boolean; load: () => Promise<string>; onClose: () => void;
}) {
  const [url, setUrl] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    load().then((u) => { if (live) setUrl(u); }, (e) => { if (live) setError(errorText(e)); });
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") onClose(); };
    window.addEventListener("keydown", onKey);
    return () => { live = false; window.removeEventListener("keydown", onKey); };
  }, [a.path, onClose]); // eslint-disable-line react-hooks/exhaustive-deps
  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="attachment-preview" role="dialog" aria-modal="true" aria-label={a.name} onClick={(e) => e.stopPropagation()}>
        <div className="attachment-preview-head small-text">
          <span className="ellipsis">{a.name}</span>
          <span className="faint">{size(a.size)}</span>
          <span className="grow" />
          {here && <button type="button" className="btn ghost small" onClick={() => void api.reveal(repo, a.path)}>Show in Finder</button>}
          <button type="button" className="btn ghost small" onClick={onClose} aria-label="Close">✕</button>
        </div>
        {error ? <ErrorBox error={error} /> : url ? <img src={url} alt={a.name} /> : <div className="attachment-preview-loading"><Spinner /></div>}
      </div>
    </div>
  );
}
