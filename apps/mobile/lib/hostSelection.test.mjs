import assert from "node:assert/strict";
import { test } from "node:test";
import { hostSelection } from "./hostSelection.ts";

function fixture(id = null) {
  const snapshots = [];
  const list = [{ id: "a", url: "https://a.invalid" }, { id: "b", url: "https://b.invalid" }];
  const store = {
    loadHosts: async () => list,
    setActiveHostId: async next => { id = next ?? ""; },
    activeHostId: async () => id,
    loadSecrets: async key => ({ token: "fake-" + key }),
  };
  return { store, snapshots, select: hostSelection(store, next => snapshots.push(next)) };
}

test("first use selects the first host, a pending switch publishes no mixed pair", async () => {
  const { store, snapshots, select } = fixture();
  await select();
  const reading = Promise.withResolvers();
  const finish = Promise.withResolvers();
  store.loadSecrets = key => { reading.resolve(key); return finish.promise; };
  const pending = select("b");
  assert.equal(await reading.promise, "b");
  assert.equal(snapshots.length, 1);
  finish.resolve({ token: "fake-b" });
  await pending;
  assert.deepEqual(snapshots.map(s => [s.host.url, s.secrets.token]), [
    ["https://a.invalid", "fake-a"], ["https://b.invalid", "fake-b"],
  ]);
});

for (const outcome of ["resolve", "reject"]) {
  test(`superseded ${outcome} cannot replace the active host`, async () => {
    const { store, snapshots, select } = fixture();
    const reading = Promise.withResolvers();
    const finish = Promise.withResolvers();
    store.loadSecrets = async id => {
      if (id === "b") return { token: "fake-b" };
      reading.resolve();
      return finish.promise;
    };
    const first = select("a");
    await reading.promise;
    await select("b");
    finish[outcome]({ token: "fake-a" });
    await first;
    assert.equal(snapshots.length, 1);
    assert.equal(snapshots[0].host.id, "b");
    assert.equal(snapshots[0].secrets.token, "fake-b");
  });
}

test("no old credentials survive a failed read or a missing selection", async () => {
  const { store, snapshots, select } = fixture("a");
  await select();
  store.loadSecrets = async () => { throw new Error("private-marker"); };
  await select("b");
  store.loadSecrets = async () => null;
  await select("b");
  await select("removed");
  for (const snapshot of snapshots.slice(1)) {
    assert.equal(snapshot.host, null);
    assert.equal(snapshot.secrets, null);
    assert.ok(!JSON.stringify(snapshot).includes("private-marker"));
  }
  assert.ok(snapshots[1].error);
  assert.ok(snapshots[2].error);
});

test("explicit sign-out wins over delayed reads and remains disconnected on reload", async () => {
  const { store, snapshots, select } = fixture("a");
  const reading = Promise.withResolvers();
  const finish = Promise.withResolvers();
  store.loadSecrets = () => { reading.resolve(); return finish.promise; };
  const first = select();
  await reading.promise;
  await select(null);
  finish.resolve({ token: "fake-a" });
  await first;
  await select();
  assert.equal(snapshots.length, 2);
  for (const s of snapshots) {
    assert.equal(s.host, null);
    assert.equal(s.secrets, null);
    assert.equal(s.list.length, 2);
  }
});

test("a slower earlier persistence operation cannot overwrite a later switch", async () => {
  const { store, snapshots, select } = fixture();
  const wait = Promise.withResolvers();
  const save = store.setActiveHostId;
  store.setActiveHostId = async id => {
    if (id === "a") await wait.promise;
    await save(id);
  };
  const first = select("a");
  const last = select("b");
  wait.resolve();
  await Promise.all([first, last]);
  assert.equal(await store.activeHostId(), "b");
  assert.deepEqual(snapshots.map(s => s.host.id), ["b"]);
});
