import assert from "node:assert/strict";
import { test } from "node:test";
import { clampWidth, dragTo, shortMachineName } from "./sidePanelRules.ts";

const size = { initial: 260, min: 190, max: 520, hideBelow: 120 };

test("a width stays within the panel's limits", () => {
  assert.equal(clampWidth(50, size), 190);
  assert.equal(clampWidth(300.4, size), 300);
  assert.equal(clampWidth(5000, size), 520);
});

test("dragging well past the narrowest hides a panel that can hide", () => {
  assert.equal(dragTo(150, size, true), 190);
  assert.equal(dragTo(80, size, true), "hide");
  assert.equal(dragTo(80, size, false), 190);
});

test("computer labels leave out the owner's name", () => {
  assert.equal(shortMachineName("Sam’s Mac Mini"), "Mac Mini");
  assert.equal(shortMachineName("Sam Lee's MacBook Pro"), "MacBook Pro");
  assert.equal(shortMachineName("studio"), "studio");
  assert.equal(shortMachineName("Sam’s "), "Sam’s ");
});
