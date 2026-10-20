import assert from "node:assert/strict"
import test from "node:test"
import { deferred, loadModule, settle } from "./helpers.mjs"

async function setup() {
  const calls = []
  const runtime = {
    useSyncExternalStore: (_subscribe, read) => read(), onPush() {}, t: key => key,
    notify: { error() {} },
    api: (method, ...args) => {
      if (method === "hub_refresh") return Promise.resolve()
      const d = deferred()
      calls.push({ method, args, ...d })
      return d.promise
    },
  }
  const state = await loadModule("../src/lib/store.ts", runtime)
  const hosts = await loadModule("../src/pages/hosts-data.ts", { ...runtime, ...state })
  state.store.set("hosts", { assignments: {}, applied: false })
  return { ...state, ...hosts, calls }
}

test("a failed provider assignment is excluded from a subsequent queued assignment", async () => {
  const { store, saveAssignments, calls } = await setup()
  const first = saveAssignments(value => ({ ...value, first: true }), "failed")
  const second = saveAssignments(value => ({ ...value, second: true }), "failed")
  assert.deepEqual(store.get("hosts").assignments, { first: true, second: true })
  await settle()
  calls[0].reject(new Error("failed"))
  await first
  await settle()
  assert.deepEqual(calls[1].args, [{ second: true }])
  calls[1].resolve({ assignments: { second: true } })
  await second
  assert.deepEqual(store.get("hosts").assignments, { second: true })
})

test("a late overview refresh updates the catalog without reverting newer host state", async () => {
  const { store, OVERVIEW_KEY, loadOverview, calls } = await setup()
  const reading = loadOverview()
  store.set("hosts", { assignments: { current: true }, applied: true })
  calls[0].resolve({ providers: [{ id: "current" }], lists: [], state: { assignments: {}, applied: false } })
  await reading
  assert.equal(store.get("hosts").applied, true)
  assert.equal(store.get(OVERVIEW_KEY).providers[0].id, "current")
})

test("an older overview cannot restore a provider removed by a newer refresh", async () => {
  const { store, OVERVIEW_KEY, loadOverview, calls } = await setup()
  const first = loadOverview(), second = loadOverview()
  calls[1].resolve({ providers: [], lists: [], state: {} })
  await second
  calls[0].resolve({ providers: [{ id: "removed" }], lists: [], state: {} })
  await first
  assert.deepEqual(store.get(OVERVIEW_KEY).providers, [])
})

test("source freshness follows the last check and a command reply replaces only its own row", async () => {
  const { store, OVERVIEW_KEY, freshness, replaceProvider } = await setup()
  const check = (patch) => ({ fresh: true, added: 0, removed: 0, count: 5, checked_at: 1, ...patch })
  assert.equal(freshness({ id: "a", source: { check: null, copy: "fresh" } }), "unknown")
  assert.equal(freshness({ id: "a" }), "unknown")
  assert.equal(freshness({ id: "a", source: { check: check({}), copy: "fresh" } }), "fresh")
  assert.equal(freshness({ id: "a", source: { check: check({ fresh: false, added: 2 }), copy: "fresh" } }), "changed")
  assert.equal(freshness({ id: "a", source: { check: check({ fresh: true, removed: 1 }), copy: "fresh" } }), "changed")
  store.set(OVERVIEW_KEY, { providers: [{ id: "a", name: "A", auto: false }, { id: "b", name: "B", auto: false }], lists: [] })
  replaceProvider({ id: "b", name: "B", auto: true, source: { check: check({}), copy: "fresh" } })
  const [a, b] = store.get(OVERVIEW_KEY).providers
  assert.equal(a.auto, false)
  assert.equal(b.auto, true)
  assert.equal(freshness(b), "fresh")
})
