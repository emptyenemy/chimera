import { invoke } from "@tauri-apps/api/core"
import { deliverPush, type BridgeApi } from "./bridge"

type Reply = { ok: boolean; data?: unknown; error?: string }
type Snapshot = Record<string, unknown> & { _errors?: Record<string, string> }

export function desktop() {
  return "__TAURI_INTERNALS__" in window
}
export function companion() {
  return Boolean(document.querySelector('meta[name="chimera-lan"]'))
}

export async function connectRust(bridge: BridgeApi) {
  const local = desktop()
  let key = ""
  if (!local) {
    const fragment = new URLSearchParams(location.hash.slice(1))
    key =
      fragment.get("pair") || sessionStorage.getItem("chimera-session") || ""
    if (fragment.has("pair")) history.replaceState(null, "", location.pathname)
    if (!/^[0-9a-f]{64}$/.test(key))
      throw new Error("Откройте ссылку из Chimera на компьютере")
    sessionStorage.setItem("chimera-session", key)
  }
  const watched = new Set([
    "winws",
    "proxy",
    "tg",
    "hosts",
    "dnsStatus",
    "selfupdate",
    "components",
    "trial",
    "autotune",
  ])
  let stopped = false
  let next = 0
  let running = false
  let dirty = false
  let interval = 1600
  let previous = ""
  const requested = new Set<string>()
  let lang: string | undefined
  const send = async (method: string, args: unknown[]): Promise<Reply> => {
    const request = { method, args, lang }
    if (local) return invoke<Reply>("chimera", { request })
    const resp = await fetch("/api", {
      method: "POST",
      cache: "no-store",
      credentials: "omit",
      redirect: "error",
      headers: { "Content-Type": "application/json", "X-Chimera-Token": key },
      body: JSON.stringify(request),
    })
    if (resp.status === 403) {
      stopped = true
      sessionStorage.removeItem("chimera-session")
      throw new Error("Доступ отключён. Откройте новую ссылку из Chimera.")
    }
    if (!resp.ok) throw new Error("Chimera HTTP " + resp.status)
    return resp.json()
  }
  function schedule(ms = 1600) {
    window.clearTimeout(next)
    if (!stopped)
      next = window.setTimeout(() => {
        void refresh()
      }, ms)
  }
  async function refresh() {
    if (running) {
      dirty = true
      return
    }
    if (document.hidden || stopped) return
    running = true
    const keys = [...(requested.size ? requested : watched)]
    requested.clear()
    const ts = Date.now() / 1000
    try {
      const result = await send("hub_refresh", [keys])
      if (!result.ok) throw new Error(result.error)
      const snap = result.data as Snapshot
      const active =
        (snap.autotune as { active?: { phase?: string } })?.active?.phase ===
        "running"
      const fingerprint = JSON.stringify(snap)
      interval =
        active || watched.has("tgStats")
          ? 1000
          : previous === fingerprint
            ? Math.min(10000, interval * 2)
            : 1800
      previous = fingerprint
      for (const k of keys)
        if (k in snap || snap._errors?.[k]) {
          deliverPush("hub", {
            key: k,
            data: snap[k],
            error: snap._errors?.[k],
            ts,
          })
        }
      document.documentElement.removeAttribute("data-disconnected")
    } catch {
      if (!local)
        document.documentElement.setAttribute("data-disconnected", "true")
    } finally {
      running = false
      schedule(dirty || requested.size ? 40 : interval)
      dirty = false
    }
  }
  bridge.call = async (method, argsJson) => {
    const args = JSON.parse(argsJson) as unknown[]
    if (method === "hub_watch") {
      for (const name of args[0] as string[]) {
        if (args[1]) watched.add(name)
        else watched.delete(name)
      }
      schedule(0)
      return '{"ok":true}'
    }
    if (method === "hub_refresh") {
      if (Array.isArray(args[0])) for (const key of args[0]) requested.add(key)
      schedule(0)
      return '{"ok":true}'
    }
    const result = await send(method, args)
    if (result.ok) {
      if (method === "i18n_get") lang = (result.data as { lang: string }).lang
      if (method === "block_check_start" || method === "chebur_check_start") {
        const name = method === "block_check_start" ? "blockDone" : "cheburDone"
        const data = result.data as { results: unknown[] }
        window.setTimeout(
          () =>
            deliverPush(name, { _request_id: args[1], results: data.results }),
          0
        )
      }
      if (
        !/(_state|_status|_stats|_log|_read|_get|_list|_find|_all|_index|_preview)$/.test(
          method
        )
      )
        schedule(120)
    }
    return JSON.stringify(result)
  }
  document.addEventListener("visibilitychange", () => {
    if (!document.hidden) schedule(0)
  })
  schedule()
}
