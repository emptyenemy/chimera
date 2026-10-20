/* «Всегда напрямую»: списки, которых не касается никто — ни стратегии обхода, ни прокси, ни
   hosts. Выбор общий и хранится у прокси (состояние хаба "proxy" → direct_lists), поэтому
   тот же блок стоит на страницах «Прокси» и «Списки» и показывает одно и то же. */

import { ListChecks } from "@/components/app/list-checks"
import { FieldDescription } from "@/components/ui/field"
import { Skeleton } from "@/components/ui/skeleton"
import { saveDirect, type DirectView } from "@/lib/direct-lists"
import { t } from "@/lib/i18n"
import { useStore } from "@/lib/store"

export function DirectLists({ prefix }: { prefix: string }) {
  const st = useStore<DirectView>("proxy")
  if (!st) return <Skeleton className="h-16 w-full" />
  const all = st.all_lists ?? []
  return (
    <div className="flex flex-col gap-3" data-testid={`${prefix}-body`}>
      <FieldDescription>{t("direct.desc")}</FieldDescription>
      <FieldDescription data-testid={`${prefix}-builtin`}>{t("direct.builtin")}</FieldDescription>
      <ListChecks
        all={all}
        selected={st.direct_lists ?? []}
        prefix={prefix}
        legend={t("direct.title")}
        onToggle={(name, on) => void saveDirect(name, on)}
      />
    </div>
  )
}
