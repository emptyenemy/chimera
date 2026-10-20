/* Hosts — разблокировка сервисов подменой IP в системном hosts-файле.

   Провайдеры бывают двух типов: dns (резолвит домены из списков через свой DoH/UDP на
   лету) и static (готовый набор host -> IP из файла: домены не выбираются, набор
   применяется целиком или не применяется вовсе). Модель выбора одна: провайдер слева,
   справа — что через него разблокировать (списки доменов для dns, переключатель для
   static). Лёгкое состояние приходит из хаба (стор "hosts"), тяжёлое — hosts_overview. */

import { useEffect, useRef, useState } from "react"
import {
  CircleAlertIcon,
  ListChecksIcon,
  LockIcon,
  PackageIcon,
  RefreshCwIcon,
  ServerIcon,
  SlidersHorizontalIcon,
} from "lucide-react"
import { cn } from "cn"

import { Page } from "@/components/app/page"
import { StatusDot } from "@/components/app/status-dot"
import { TrialButton } from "@/components/app/trial"
import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Card, CardAction, CardContent, CardHeader, CardTitle } from "@/components/ui/card"
import { Checkbox } from "@/components/ui/checkbox"
import { Empty, EmptyDescription, EmptyHeader, EmptyMedia, EmptyTitle } from "@/components/ui/empty"
import { Field, FieldContent, FieldGroup, FieldLabel, FieldSet, FieldLegend } from "@/components/ui/field"
import { Item, ItemActions, ItemContent, ItemDescription, ItemGroup, ItemMedia, ItemTitle } from "@/components/ui/item"
import { Skeleton } from "@/components/ui/skeleton"
import { Spinner } from "@/components/ui/spinner"
import { Switch } from "@/components/ui/switch"
import { api } from "@/lib/bridge"
import { fmtNum } from "@/lib/format"
import { router } from "@/lib/router"
import { t } from "@/lib/i18n"
import { optimistic, useStore } from "@/lib/store"
import type { AppInfo } from "@/lib/types"
import { AdvancedCard } from "@/pages/hosts-advanced"
import { AddSourceButton, AddSourceDialog, FreshBadge, SourcePanel } from "@/pages/hosts-sources"
import {
  OVERVIEW_KEY,
  isDns,
  isUnavailable,
  agoText,
  loadOverview,
  saveAssignments,
  toneClass,
  type Assignments,
  type HostsView,
  type Overview,
  type Ping,
  type Provider,
} from "@/pages/hosts-data"


const dnsAssigned = (a: Assignments, pid: string): string[] => {
  const v = a[pid]
  return Array.isArray(v) ? v : []
}

function listOwner(name: string, assignments: Assignments): string | null {
  for (const pid of Object.keys(assignments)) if (dnsAssigned(assignments, pid).includes(name)) return pid
  return null
}

// --- привязки ----------------------------------------------------------------------

// Привязка списка к dns-провайдеру: список у одного провайдера за раз, применяется сразу.
function toggleListAssignment(provider: string, name: string, checked: boolean) {
  return saveAssignments((assignments) => {
    const mapping: Assignments = {}
    for (const [pid, v] of Object.entries(assignments)) mapping[pid] = Array.isArray(v) ? v.filter((x) => x !== name) : v
    if (checked) mapping[provider] = [...dnsAssigned(mapping, provider), name]
    for (const pid of Object.keys(mapping)) if (Array.isArray(mapping[pid]) && !(mapping[pid] as string[]).length) delete mapping[pid]
    return mapping
  }, t("hosts.assign.failed"))
}

// static ничего не выбирает списками — привязка это просто «включён/нет» (true в assignments)
function toggleStaticAssignment(id: string, checked: boolean) {
  return saveAssignments((assignments) => {
    const mapping: Assignments = { ...assignments }
    if (checked) mapping[id] = true
    else delete mapping[id]
    return mapping
  }, t("hosts.static.failed"))
}

// --- статус --------------------------------------------------------------------------

function LastSwitch({ st, providers }: { st: HostsView; providers: Provider[] | undefined }) {
  const sw = st.last_switch
  if (!sw) return null
  const name = (id: string) => providers?.find((p) => p.id === id)?.name || id
  const ago = agoText(sw.when)
  return (
    <Alert data-testid="hosts-last-switch">
      <RefreshCwIcon />
      <AlertTitle>{t("hosts.switch.title")}</AlertTitle>
      <AlertDescription>
        {name(sw.from)} → {name(sw.to)} — {sw.reason}
        {ago && ` · ${ago}`}
      </AlertDescription>
    </Alert>
  )
}

function StatusCard({ st }: { st: HostsView }) {
  const app = useStore<AppInfo>("app")
  const [busy, setBusy] = useState(false)
  const on = !!st.applied
  const bound = Object.values(st.assignments ?? {}).some((v) => (Array.isArray(v) ? v.length : v))
  const noAdmin = app?.admin === false
  const count = st.count ?? 0
  const pct = st.health?.total ? Math.round((st.health.ratio || 0) * 100) : null

  let title
  if (on) {
    title = (
      <>
        {t("hosts.status.on", { count, n: fmtNum(count) })}
        {pct !== null && (
          <>
            {" · "}
            <span className={cn("font-medium", toneClass(pct))} title={t("hosts.status.aliveTip")} data-testid="hosts-alive">
              {t("hosts.status.alive", { pct })}
            </span>
          </>
        )}
      </>
    )
  } else if (noAdmin) title = <span className="text-warning">{t("hosts.status.noAdmin")}</span>
  else if (!bound) title = <span className="text-warning">{t("hosts.status.noBound")}</span>
  else title = t("hosts.status.off")

  const toggle = async () => {
    setBusy(true)
    const target = !on
    try {
      await optimistic("hosts", { applied: target }, () => api("hosts_set_enabled", target), {
        errorTitle: t(target ? "hosts.toggle.failedOn" : "hosts.toggle.failedOff"),
      })
    } catch {
      /* тост уже показан */
    } finally {
      setBusy(false)
    }
  }

  return (
    <Card size="sm" data-testid="hosts-status" data-state={on ? "on" : "off"} className={on ? "ring-primary/40" : undefined}>
      <CardContent className="flex flex-row items-center gap-4">
        <StatusDot tone={on ? "on" : "off"} />
        <div className="min-w-0 grow truncate font-semibold" data-testid="hosts-status-title">
          {title}
        </div>
        <TrialButton kind="hosts" target={on ? "off" : "on"} disabled={busy || noAdmin || (!on && !bound)} />
        <Button
          size="sm"
          variant={on ? "destructive" : "default"}
          data-testid="hosts-toggle"
          disabled={busy || (!on && (noAdmin || !bound))}
          onClick={() => void toggle()}
        >
          {busy && <Spinner data-icon="inline-start" />}
          {on ? t("hosts.status.disable") : t("hosts.status.enable")}
        </Button>
      </CardContent>
    </Card>
  )
}

// --- провайдеры -----------------------------------------------------------------------

function PingView({ ping }: { ping: Ping | undefined }) {
  if (!ping)
    return (
      <>
        <StatusDot />
        <span className="text-muted-foreground">…</span>
      </>
    )
  if (!ping.ok)
    return (
      <>
        <StatusDot tone="err" />
        <span className="text-muted-foreground">{t("hosts.ping.none")}</span>
      </>
    )
  if (ping.ms == null)
    return (
      <>
        <StatusDot tone="ok" />
        <span className="text-muted-foreground">{t("hosts.ping.up")}</span>
      </>
    )
  return (
    <>
      <StatusDot tone={ping.ms < 80 ? "ok" : ping.ms < 250 ? "warn" : "err"} />
      <span className="tabular-nums">{t("hosts.ping.ms", { ms: fmtNum(ping.ms) })}</span>
    </>
  )
}

function ProviderRow({
  p,
  st,
  selected,
  ping,
  onSelect,
}: {
  p: Provider
  st: HostsView
  selected: boolean
  ping: Ping | undefined
  onSelect: () => void
}) {
  const stat = !isDns(p)
  const unavailable = isUnavailable(p)
  const assigned = st.assignments?.[p.id]
  const boundCount = stat ? (assigned ? 1 : 0) : Array.isArray(assigned) ? assigned.length : 0
  const health = st.health?.providers?.[p.id]
  const pct = health?.total ? Math.round((health.ratio || 0) * 100) : null

  let desc: string
  if (unavailable) desc = p.reason ?? ""
  else if (stat) desc = p.builtin || !p.url ? t("hosts.provider.builtin") : p.url
  else desc = p.servers?.length ? p.servers.join(" · ") : p.doh || "—"

  return (
    <Item
      variant="outline"
      size="sm"
      role="radio"
      aria-checked={selected}
      aria-disabled={unavailable}
      tabIndex={unavailable ? -1 : 0}
      data-testid={`hosts-provider-${p.id}`}
      data-state={selected ? "selected" : undefined}
      title={unavailable ? p.reason : undefined}
      className={cn(
        "cursor-pointer outline-none focus-visible:ring-2 focus-visible:ring-ring/50",
        selected && "border-primary/40 bg-muted",
        unavailable && "cursor-not-allowed opacity-60"
      )}
      onClick={() => !unavailable && onSelect()}
      onKeyDown={(e) => {
        if (!unavailable && e.target === e.currentTarget && (e.key === "Enter" || e.key === " ")) {
          e.preventDefault()
          onSelect()
        }
      }}
    >
      <ItemMedia variant="icon">{stat ? <PackageIcon /> : p.doh ? <LockIcon /> : <ServerIcon />}</ItemMedia>
      <ItemContent>
        <ItemTitle>
          {p.name}
          {boundCount > 0 && <Badge variant="secondary">{stat ? t("hosts.provider.on") : boundCount}</Badge>}
          {stat && !unavailable && <FreshBadge p={p} />}
          {pct !== null && (
            <Badge variant="outline" className={toneClass(pct)}>
              {pct}%
            </Badge>
          )}
        </ItemTitle>
        <ItemDescription className={cn(unavailable && "text-destructive", stat && !p.builtin && "break-all")}>{desc}</ItemDescription>
      </ItemContent>
      <ItemActions>
        <div className="flex items-center gap-1.5 whitespace-nowrap">
          {unavailable ? <span className="text-muted-foreground">—</span> : <PingView ping={ping} />}
        </div>
      </ItemActions>
    </Item>
  )
}

function ProvidersCard({
  providers,
  st,
  selected,
  pings,
  onSelect,
  onAdd,
}: {
  providers: Provider[] | undefined
  st: HostsView
  selected: string | null
  pings: Record<string, Ping>
  onSelect: (id: string) => void
  onAdd: () => void
}) {
  let body
  if (!providers) {
    body = (
      <div className="flex flex-col gap-2">
        {Array.from({ length: 3 }, (_, i) => (
          <Skeleton key={i} className="h-14 w-full" />
        ))}
      </div>
    )
  } else if (!providers.length) {
    body = (
      <Empty className="p-6">
        <EmptyHeader>
          <EmptyMedia variant="icon">
            <ServerIcon />
          </EmptyMedia>
          <EmptyTitle>{t("hosts.provider.empty.title")}</EmptyTitle>
          <EmptyDescription>{t("hosts.provider.empty.desc")}</EmptyDescription>
        </EmptyHeader>
      </Empty>
    )
  } else {
    body = (
      <div className="flex flex-col gap-3">
        <ItemGroup className="gap-2" role="radiogroup" aria-label={t("hosts.provider.title")} data-testid="hosts-providers">
          {providers.map((p) => (
            <ProviderRow
              key={p.id}
              p={p}
              st={st}
              selected={p.id === selected}
              ping={pings[p.id]}
              onSelect={() => onSelect(p.id)}
            />
          ))}
        </ItemGroup>
        {providers.some((p) => !isDns(p)) && (
          <p className="text-xs text-muted-foreground" data-testid="hosts-sources-hint">
            {t("hosts.src.hint")}
          </p>
        )}
      </div>
    )
  }
  return (
    <Card size="sm" className="min-w-0" data-testid="hosts-providers-card">
      <CardHeader>
        <CardTitle>{t("hosts.provider.title")}</CardTitle>
        <CardAction className="flex flex-wrap justify-end gap-1">
          <AddSourceButton onClick={onAdd} />
          <Button variant="ghost" size="sm" data-testid="hosts-manage" onClick={() => router.go("providers")}>
            <SlidersHorizontalIcon data-icon="inline-start" />
            {t("providers.manage")}
          </Button>
        </CardAction>
      </CardHeader>
      <CardContent>{body}</CardContent>
    </Card>
  )
}

// --- правая карточка: что разблокировать через выбранного провайдера ------------------------

function SitesCard({
  overview,
  st,
  provider,
  onSourceDeleted,
}: {
  overview: Overview | undefined
  st: HostsView
  provider: Provider | undefined
  onSourceDeleted: () => void
}) {
  if (provider && !isDns(provider)) {
    const on = !!st.assignments?.[provider.id]
    return (
      <Card size="sm" className="min-w-0" data-testid="hosts-sites">
        <CardHeader>
          <CardTitle>{provider.name}</CardTitle>
        </CardHeader>
        <CardContent className="flex flex-col gap-4">
          <Field orientation="horizontal">
            <FieldLabel htmlFor="hosts-static-switch" className="font-normal">
              {t("hosts.static.apply", { name: provider.name })}
            </FieldLabel>
            <Switch
              id="hosts-static-switch"
              data-testid="hosts-static-toggle"
              checked={on}
              onCheckedChange={(v) => void toggleStaticAssignment(provider.id, v)}
            />
          </Field>
          <SourcePanel key={provider.id} provider={provider} onDeleted={onSourceDeleted} />
        </CardContent>
      </Card>
    )
  }

  const assignments = st.assignments ?? {}
  const nameOf = (id: string) => overview?.providers.find((p) => p.id === id)?.name || id
  let body
  if (!overview) {
    body = (
      <div className="flex flex-col gap-2">
        {Array.from({ length: 4 }, (_, i) => (
          <Skeleton key={i} className="h-8 w-full" />
        ))}
      </div>
    )
  } else if (!overview.lists.length) {
    body = (
      <Empty className="p-6">
        <EmptyHeader>
          <EmptyMedia variant="icon">
            <ListChecksIcon />
          </EmptyMedia>
          <EmptyTitle>{t("hosts.sites.empty.title")}</EmptyTitle>
          <EmptyDescription>{t("hosts.sites.empty.desc")}</EmptyDescription>
        </EmptyHeader>
      </Empty>
    )
  } else {
    body = (
      <FieldSet>
        <FieldLegend className="sr-only">{t("hosts.sites.title")}</FieldLegend>
        <FieldGroup className="grid grid-cols-[repeat(auto-fill,minmax(170px,1fr))] gap-x-4 gap-y-3" data-slot="checkbox-group">
          {overview.lists.map((l) => {
            const owner = listOwner(l.name, assignments)
            const mine = !!provider && owner === provider.id
            const elsewhere = !!owner && !mine
            return (
              <Field key={l.name} orientation="horizontal" data-disabled={!provider || elsewhere ? true : undefined}>
                <Checkbox
                  id={`hosts-list-${l.name}`}
                  data-testid={`hosts-list-${l.name}`}
                  checked={mine}
                  disabled={!provider || elsewhere}
                  onCheckedChange={(on) => provider && void toggleListAssignment(provider.id, l.name, on)}
                />
                <FieldContent className="min-w-0 flex-row items-center justify-between gap-2">
                  <FieldLabel htmlFor={`hosts-list-${l.name}`} className="font-normal">
                    {l.name}
                  </FieldLabel>
                  {elsewhere ? (
                    <span className="truncate text-xs text-muted-foreground">→ {nameOf(owner)}</span>
                  ) : (
                    <span className="text-xs text-muted-foreground tabular-nums">{fmtNum(l.count)}</span>
                  )}
                </FieldContent>
              </Field>
            )
          })}
        </FieldGroup>
      </FieldSet>
    )
  }
  return (
    <Card size="sm" className="min-w-0" data-testid="hosts-sites">
      <CardHeader>
        <CardTitle>{provider ? t("hosts.sites.via", { name: provider.name }) : t("hosts.sites.title")}</CardTitle>
      </CardHeader>
      <CardContent>{body}</CardContent>
    </Card>
  )
}

// --- страница ---------------------------------------------------------------------------

export function HostsPage() {
  const st = useStore<HostsView>("hosts")
  const overview = useStore<Overview>(OVERVIEW_KEY)
  const [chosen, setChosen] = useState<string | null>(null)
  const [adding, setAdding] = useState(false)
  const [pings, setPings] = useState<Record<string, Ping>>({})
  const pinging = useRef(false)
  const providers = overview?.providers

  useEffect(() => {
    void loadOverview()
  }, [])

  // Автопинг: свой цикл на тик, все провайдеры параллельно, без наложения. Результат
  // рисуется сразу по приходу: недоступный провайдер отвечает таймаутом в секунды и не
  // должен держать «…» у остальных.
  useEffect(() => {
    // недоступный встроенный набор пинговать нечего — причина уже показана в строке
    const targets = (providers ?? []).filter((p) => !isUnavailable(p))
    if (!targets.length) return
    let stopped = false
    const run = async () => {
      if (pinging.current) return
      pinging.current = true
      try {
        await Promise.allSettled(
          targets.map(async (p) => {
            let r: Ping
            try {
              r = (await api<Ping | null>("hosts_ping_one", p.id)) ?? { ok: false, ms: null }
            } catch {
              r = { ok: false, ms: null }
            }
            if (!stopped) setPings((prev) => ({ ...prev, [p.id]: r }))
          })
        )
      } finally {
        pinging.current = false
      }
    }
    void run()
    const id = window.setInterval(() => void run(), 2500)
    return () => {
      stopped = true
      window.clearInterval(id)
    }
  }, [providers])

  // выбранный провайдер: явный выбор, а пока его нет (или провайдера удалили) — первый доступный
  const selected =
    (chosen && providers?.some((p) => p.id === chosen) ? chosen : providers?.find((p) => !isUnavailable(p))?.id) ?? null
  const provider = providers?.find((p) => p.id === selected)
  const state = st ?? {}

  return (
    <Page id="hosts" title={t("nav.hosts")}>
      {st?.error && (
        <Alert variant="destructive" data-testid="hosts-error">
          <CircleAlertIcon />
          <AlertDescription>{st.error}</AlertDescription>
        </Alert>
      )}
      <LastSwitch st={state} providers={providers} />
      {st ? <StatusCard st={st} /> : <Skeleton className="h-14 w-full" data-testid="hosts-loading" />}
      <div className="@container">
        <div className="grid grid-cols-1 items-start gap-4 @2xl:grid-cols-2">
          <ProvidersCard
            providers={providers}
            st={state}
            selected={selected}
            pings={pings}
            onSelect={setChosen}
            onAdd={() => setAdding(true)}
          />
          <SitesCard overview={overview} st={state} provider={provider} onSourceDeleted={() => setChosen(null)} />
        </div>
      </div>
      {adding && <AddSourceDialog onClose={() => setAdding(false)} onAdded={setChosen} />}
      <AdvancedCard st={state} providers={providers} />
    </Page>
  )
}
