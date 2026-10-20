import assert from "node:assert/strict"
import test from "node:test"
import { loadModule } from "./helpers.mjs"

const data = await loadModule("../src/pages/strategies-data.ts", {
  api: () => Promise.reject(new Error("unused")), confirmDialog: () => Promise.resolve(false), t: key => key, notify: {},
})

const list = [
  { id: "general", format: "zapret1", custom: false, runnable: true },
  { id: "user-a", format: "zapret2", custom: true, runnable: false },
  { id: "user-b", format: "zapret1", custom: true, runnable: true },
]

test("a running strategy wins, then the pick, then the last one, and unusable ones are skipped", () => {
  const st = { strategies: list, current: null, last_strategy: "user-b" }
  assert.equal(data.selectedStrategy(st, "general"), "general")
  assert.equal(data.selectedStrategy(st, null), "user-b")
  assert.equal(data.selectedStrategy({ ...st, current: "general" }, "user-b"), "general")
  // winws2-стратегия на zapret1 не выбирается, пока её не запустили; запущенная остаётся
  assert.equal(data.selectedStrategy({ ...st, last_strategy: "user-a" }, "user-a"), "general")
  assert.equal(data.selectedStrategy({ ...st, current: "user-a" }, null), "user-a")
  // выбор из прошлого движка, которого нет в списке нового, отбрасывается
  assert.equal(data.selectedStrategy({ ...st, last_strategy: "gone" }, "gone"), "general")
  assert.equal(data.selectedStrategy(undefined, null), null)
  assert.equal(data.selectedStrategy({ strategies: [], last_strategy: "x" }, null), "x")
})

test("a winws2 strategy is checked only by winws2, a winws1 one by the current engine", () => {
  assert.equal(data.checkEngine("zapret2", "zapret1"), "zapret2")
  assert.equal(data.checkEngine("zapret1", "zapret1"), "zapret1")
  assert.equal(data.checkEngine("zapret1", "zapret2"), "zapret2")
  assert.equal(data.checkEngine("zapret1", undefined), "zapret2")
  assert.equal(data.isRunnable({ id: "x", runnable: false }), false)
  assert.equal(data.isRunnable({ id: "x" }), true)
})
