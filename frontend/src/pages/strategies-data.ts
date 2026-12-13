/* Данные страницы «Стратегии»: формы ответов winws_state и свои стратегии. Чистые функции
   лежат здесь (а не в компонентах), чтобы их можно было проверить без отрисовки. */

import { api } from "@/lib/bridge"
import { confirmDialog } from "@/lib/dialogs"
import { t } from "@/lib/i18n"
import { notify } from "@/lib/notify"

export type Engine = "zapret2" | "zapret1"

export const ENGINES: Engine[] = ["zapret2", "zapret1"]

export interface Strategy {
  id: string
  name?: string
  desc?: string
  /** Формат файла: у встроенных он равен текущему движку, у своих задан автором. */
  format?: Engine
  custom?: boolean
  /** false — стратегия winws2 на движке zapret1: в списке есть, запустить нельзя. */
  runnable?: boolean
}

export interface WinwsFull {
  running?: boolean
  external?: boolean
  current?: string | null
  last_strategy?: string | null
  autostart?: boolean
  lists?: string[]
  all_lists?: string[]
  windivert?: string | null
  strategies?: Strategy[]
  youtube_ws?: string
  engine?: Engine
  /** Скачан ли движок: недостающий докачивается при первом запуске. */
  engines?: Partial<Record<Engine, boolean>>
  error?: string
}

/** Ответ winws_strategy_get / winws_strategy_save. */
export interface StrategyDoc {
  id: string
  name: string
  desc: string
  format: Engine
  custom: boolean
  text: string
  warning?: string | null
}

/** Ответ winws_strategy_check. */
export interface StrategyCheck {
  ok: boolean
  engine: Engine
  message: string
  translated: boolean
}

export const isRunnable = (s: Strategy | undefined) => !!s && s.runnable !== false

/** Движок для проверки: стратегию winws2 проверяет только winws2, а winws1 — текущий движок
    (на zapret2 — после перевода). */
export function checkEngine(format: Engine, current: Engine | undefined): Engine {
  return format === "zapret2" ? "zapret2" : (current ?? "zapret2")
}

/** Какая стратегия выбрана: запущенная важнее выбора, потом последняя, потом первая годная.
    Стратегия, которой нет в списке движка или которую он не запускает, не выбирается. */
export function selectedStrategy(st: WinwsFull | undefined, picked: string | null): string | null {
  if (!st) return null
  const list = st.strategies ?? []
  const usable = (id: string | null | undefined): id is string =>
    !!id && (!list.length || list.some((s) => s.id === id && (isRunnable(s) || id === st.current)))
  for (const id of [st.current, picked, st.last_strategy]) if (usable(id)) return id
  return list.find(isRunnable)?.id ?? null
}

const msg = (e: unknown) => (e instanceof Error ? e.message : String(e))

/** Удалить свою стратегию после подтверждения; true — удалена. */
export async function deleteStrategy(id: string, name: string): Promise<boolean> {
  const ok = await confirmDialog({
    title: t("strat.del.title", { name }),
    description: t("strat.del.desc"),
    confirmText: t("strat.del.confirm"),
    destructive: true,
  })
  if (!ok) return false
  try {
    await api("winws_strategy_delete", id)
    notify.success(t("strat.del.done", { name }))
    return true
  } catch (e) {
    notify.error(t("strat.del.failed"), msg(e))
    return false
  }
}
