// Sent attachments in the transcript (#156): the message text with its
// reference tokens (`[Image #1]`, `[File #2: spec.pdf]`) as small links,
// the chips under it, and the preview they open (images in an overlay,
// other files shown in Finder).

import { Fragment, useCallback, useEffect, useState } from "react";
import { api, errorText, type ChatAttachment } from "../api";
import { ErrorBox, Spinner } from "../ui";
import { splitAttachmentTokens } from "../../../../packages/pons-client/src/attachmentRefs";
import { PaperclipIcon, size } from "./ChatComposer";

function isImage(a: ChatAttachment) {
  return a.mime.startsWith("image/");
}

/** Open an attachment: images in the preview overlay, files in Finder. */
function useOpener() {
  const [open, setOpen] = useState<ChatAttachment | null>(null);
  const show = (a: ChatAttachment) => {
    if (isImage(a)) setOpen(a);
    else void api.reveal(a.path);
  };
  const close = useCallback(() => setOpen(null), []);
  const overlay = open ? <AttachmentPreview attachment={open} onClose={close} /> : null;
  return { show, overlay };
}

/** A user message: its text with tokens as links, then its attachment chips. */
export function UserMessage({ text, attachments }: { text: string; attachments: ChatAttachment[] }) {
  const { show, overlay } = useOpener();
  return (
    <>
      {text && (
        <div className="chat-bubble selectable">
          {splitAttachmentTokens(text).map((part, i) => {
            if (typeof part === "string") return <Fragment key={i}>{part}</Fragment>;
            const a = attachments[part.n - 1];
            if (!a) return <Fragment key={i}>{part.token}</Fragment>;
            return (
              <button key={i} type="button" className="attachment-ref" title={isImage(a) ? `Preview ${a.name}` : `Show ${a.name} in Finder`}
                onClick={() => show(a)}>
                {part.token.slice(1, -1)}
              </button>
            );
          })}
        </div>
      )}
      {attachments.length > 0 && (
        <div className="chat-attachments">
          {attachments.map((a, i) => (
            <button key={a.path} type="button" className="attachment-chip" title={a.path} onClick={() => show(a)}>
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

function AttachmentPreview({ attachment: a, onClose }: { attachment: ChatAttachment; onClose: () => void }) {
  const [url, setUrl] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    let live = true;
    api.attachmentPreview(a.path).then((u) => { if (live) setUrl(u); }, (e) => { if (live) setError(errorText(e)); });
    const onKey = (e: KeyboardEvent) => { if (e.key === "Escape") onClose(); };
    window.addEventListener("keydown", onKey);
    return () => { live = false; window.removeEventListener("keydown", onKey); };
  }, [a.path, onClose]);
  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div className="attachment-preview" role="dialog" aria-modal="true" aria-label={a.name} onClick={(e) => e.stopPropagation()}>
        <div className="attachment-preview-head small-text">
          <span className="ellipsis">{a.name}</span>
          <span className="faint">{size(a.size)}</span>
          <span className="grow" />
          <button type="button" className="btn ghost small" onClick={() => void api.reveal(a.path)}>Show in Finder</button>
          <button type="button" className="btn ghost small" onClick={onClose} aria-label="Close">✕</button>
        </div>
        {error ? <ErrorBox error={error} /> : url ? <img src={url} alt={a.name} /> : <div className="attachment-preview-loading"><Spinner /></div>}
      </div>
    </div>
  );
}
