import assert from "node:assert/strict";
import { test } from "node:test";
import {
  attachmentToken,
  insertTokens,
  removeAttachmentToken,
  splitAttachmentTokens,
  syncAttachmentTokens,
} from "../src/attachmentRefs";

const img = { name: "shot.png", mime: "image/png" };
const pdf = { name: "spec [v2].pdf", mime: "application/pdf" };
const txt = { name: "notes.txt", mime: "text/plain" };

test("tokens name images by number and files by number and name", () => {
  assert.equal(attachmentToken(img, 1), "[Image #1]");
  assert.equal(attachmentToken(pdf, 2), "[File #2: spec (v2).pdf]");
});

test("tokens go in at the cursor with spaces around them", () => {
  assert.deepEqual(insertTokens("", 0, [img], 1), { text: "[Image #1] ", caret: 11 });
  const r = insertTokens("look at", 7, [img, pdf], 1);
  assert.equal(r.text, "look at [Image #1] [File #2: spec (v2).pdf] ");
  assert.equal(r.caret, r.text.length);
  const mid = insertTokens("see  please", 4, [txt], 3);
  assert.equal(mid.text, "see [File #3: notes.txt] please");
  assert.equal(mid.text.slice(0, mid.caret), "see [File #3: notes.txt] ");
});

test("removing a chip removes its token and renumbers the rest", () => {
  const files = [img, pdf, txt];
  const text = "compare [Image #1] with [File #2: spec (v2).pdf] and [File #3: notes.txt]";
  assert.equal(removeAttachmentToken(text, files, 0), "compare with [File #1: spec (v2).pdf] and [File #2: notes.txt]");
  assert.equal(removeAttachmentToken(text, files, 2), "compare [Image #1] with [File #2: spec (v2).pdf] and");
  assert.equal(removeAttachmentToken("[Image #1] hi", [img], 0), "hi");
});

test("deleting a token drops its attachment and renumbers", () => {
  const files = [img, { ...img, name: "b.png" }];
  const prev = "a [Image #1] b [Image #2]";
  const next = "a [Image #1 b [Image #2]";
  const r = syncAttachmentTokens(prev, next, files);
  assert.deepEqual(r?.keep, [false, true]);
  assert.equal(r?.text, "a [Image #1 b [Image #1]");
  // Typing elsewhere drops nothing.
  assert.equal(syncAttachmentTokens(prev, `${prev}!`, files), null);
  // A token that was never in the text doesn't drop its attachment.
  assert.equal(syncAttachmentTokens("hi", "h", files), null);
});

test("messages split into text and tokens", () => {
  assert.deepEqual(splitAttachmentTokens("look at [Image #1] and [File #2: a.pdf]."), [
    "look at ",
    { token: "[Image #1]", n: 1, image: true },
    " and ",
    { token: "[File #2: a.pdf]", n: 2, image: false },
    ".",
  ]);
  assert.deepEqual(splitAttachmentTokens("no tokens [here]"), ["no tokens [here]"]);
});
