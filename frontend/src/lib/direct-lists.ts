/* Выбор списков «всегда напрямую» — общий слой для прокси, стратегий и hosts; хранится у
   прокси (состояние хаба "proxy" → direct_lists). */

import { api } from "@/lib/bridge"
import { t } from "@/lib/i18n"
import { notify } from "@/lib/notify"
import { optimistic, store } from "@/lib/store"
import { moduleLabel } from "@/pages/lists-data"

export interface DirectView {
  direct_lists?: string[]
  all_lists?: string[]
}

/** Ответ proxy_set_direct_lists: ошибки применения не отменяют сохранение выбора. */
interface DirectResult {
  apply_errors?: { module: string; error: string }[]
}

/** Отметить или снять список; true — выбор сохранён. */
export async function saveDirect(name: string, on: boolean): Promise<boolean> {
  const change = (value: unknown) => {
    const lists = ((value as DirectView | undefined)?.direct_lists ?? []).filter((n) => n !== name)
    return { direct_lists: on ? [...lists, name] : lists }
  }
  try {
    const res = await optimistic(
      "proxy",
      change,
      () => api<DirectResult | null>("proxy_set_direct_lists", change(store.confirmed("proxy")).direct_lists),
      { errorTitle: t("direct.failed") }
    )
    for (const err of res?.apply_errors ?? []) notify.warning(t("direct.applyFailed", { module: moduleLabel(err.module) }), err.error)
    return true
  } catch {
    return false
  }
}
