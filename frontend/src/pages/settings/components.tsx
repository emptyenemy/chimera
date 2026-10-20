/* Внешние компоненты, которые программа докачивает сама (modules/components.py): winws2,
   sing-box и ядро tg-ws-proxy. В сборку они не входят. Состояние — источник хаба
   `components` (прогресс загрузки приходит оттуда же); проверка и «обновить всё» живут
   в сторе, поэтому переключение вкладок их не теряет. */

import {
  ArrowUpRightIcon,
  CircleAlertIcon,
  CircleCheckIcon,
  DownloadIcon,
  ExternalLinkIcon,
  PackageIcon,
  PuzzleIcon,
  RefreshCwIcon,
  RotateCcwIcon,
  WrenchIcon,
  type LucideIcon,
} from "lucide-react"

import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import { Card, CardAction, CardContent, CardDescription, CardHeader } from "@/components/ui/card"
import { Skeleton } from "@/components/ui/skeleton"
import { Spinner } from "@/components/ui/spinner"
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "@/components/ui/table"
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip"
import { api } from "@/lib/bridge"
import { confirmDialog } from "@/lib/dialogs"
import { fmtNum, fmtVersion } from "@/lib/format"
import { t } from "@/lib/i18n"
import { notify } from "@/lib/notify"
import { store, useStore } from "@/lib/store"
import { CardTitleIcon } from "@/pages/settings/general"

export interface ComponentItem {
  name: string
  title: string
  repo: string
  present: boolean
  version: string | null
  source: "pinned" | "upstream" | "manual" | "submodule" | null
  pinned: string
  latest: string | null
  update: boolean
  busy: boolean
  progress: { done: number; total: number | null } | null
  error: string | null
  check_error?: string
}

export interface ComponentsState {
  items: ComponentItem[]
  checked_at: number | null
}

interface InstallResult extends ComponentItem {
  restart_required?: boolean
  restarted?: boolean
  restart_error?: string
}

interface View {
  checking: boolean
  updatingAll: boolean
  /** Устанавливаются по нашей команде: хаб покажет busy чуть позже, чем мы нажали. */
  starting: string[]
  /** Последний ответ components_check: свежее хаба, пока тот не догнал. */
  last: ComponentsState | null
}

export const VIEW_KEY = "settings.components"
const EMPTY: View = { checking: false, updatingAll: false, starting: [], last: null }
const view = () => store.get<View>(VIEW_KEY) ?? EMPTY
const patch = (p: Partial<View>) => store.set(VIEW_KEY, { ...view(), ...p })
const errMsg = (e: unknown) => (e instanceof Error ? e.message : String(e))

/** Состояние хаба с результатом последней проверки, если он новее. */
function merged(hub: ComponentsState | undefined, last: ComponentsState | null): ComponentsState | undefined {
  if (!hub || !last || (last.checked_at ?? 0) < (hub.checked_at ?? 0)) return hub
  // Ошибки проверки хаб не хранит: держим их, пока не пришла более поздняя сверка.
  const newer = (last.checked_at ?? 0) > (hub.checked_at ?? 0)
  const fresh = new Map(last.items.map((i) => [i.name, i]))
  return {
    checked_at: last.checked_at,
    items: hub.items.map((i) => {
      const f = fresh.get(i.name)
      if (!f) return i
      return newer ? { ...i, latest: f.latest, update: f.update, check_error: f.check_error } : { ...i, check_error: f.check_error }
    }),
  }
}

async function checkComponents(): Promise<void> {
  if (view().checking) return
  patch({ checking: true })
  try {
    const res = await api<ComponentsState>("components_check")
    patch({ checking: false, last: res })
    const failed = res.items.filter((i) => i.check_error)
    if (failed.length) notify.error(t("settings.comp.checkFailed"), failed.map((i) => `${i.title}: ${i.check_error}`).join("\n"))
    else if (res.items.some((i) => i.update)) notify.info(t("settings.comp.foundToast"))
    else notify.success(t("settings.comp.latestToast"))
  } catch (e) {
    patch({ checking: false })
    notify.error(t("settings.comp.checkFailed"), errMsg(e))
  }
}

/** Скачать и поставить один компонент; true — установка прошла. */
async function installComponent(item: ComponentItem, version: "pinned" | "latest", quiet = false): Promise<boolean> {
  patch({ starting: [...view().starting, item.name] })
  try {
    const res = await api<InstallResult>("components_install", item.name, version)
    if (!quiet) {
      const note = res.restarted ? t("settings.comp.restarted") : res.restart_required ? t("settings.comp.restartHint") : undefined
      notify.success(t("settings.comp.installed", { name: item.title, version: fmtVersion(res?.version) }), note)
    }
    if (res?.restart_error) notify.error(t("settings.comp.restartFailed", { name: item.title }), res.restart_error)
    return true
  } catch (e) {
    notify.error(t("settings.comp.installFailed", { name: item.title }), errMsg(e))
    return false
  } finally {
    patch({ starting: view().starting.filter((n) => n !== item.name) })
  }
}

async function updateOne(item: ComponentItem): Promise<void> {
  const ok = await confirmDialog({
    title: t("settings.comp.updateTitle", { name: item.title, version: fmtVersion(item.latest) }),
    description: t("settings.comp.updateDesc"),
    confirmText: t("settings.comp.updateConfirm"),
  })
  if (ok) await installComponent(item, "latest")
}

async function updateAll(items: ComponentItem[]): Promise<void> {
  const todo = items.filter((i) => i.update && !i.busy)
  if (!todo.length || view().updatingAll) return
  const ok = await confirmDialog({
    title: t("settings.comp.allTitle"),
    description: t("settings.comp.allDesc", { count: fmtNum(todo.length) }),
    confirmText: t("settings.comp.allConfirm"),
  })
  if (!ok) return
  patch({ updatingAll: true })
  let done = 0
  try {
    for (const item of todo) if (await installComponent(item, "latest", true)) done += 1
  } finally {
    patch({ updatingAll: false })
  }
  if (done) notify.success(t("settings.comp.allDone", { count: fmtNum(done) }))
}

// --- строка компонента ----------------------------------------------------------

type Tone = "default" | "secondary" | "destructive" | "outline"

interface Status {
  state: "downloading" | "error" | "missing" | "update" | "custom" | "latest" | "installed"
  label: string
  variant: Tone
  icon: LucideIcon
  spin?: boolean
  tip?: string
}

function statusOf(item: ComponentItem, busy: boolean): Status {
  if (busy) {
    const p = item.progress
    const pct = p?.total ? Math.min(100, Math.round((p.done / p.total) * 100)) : null
    return {
      state: "downloading",
      label: pct === null ? t("settings.comp.badge.downloading") : t("settings.comp.badge.downloadingPct", { pct: fmtNum(pct) }),
      variant: "secondary",
      icon: DownloadIcon,
      spin: true,
    }
  }
  if (item.error) return { state: "error", label: t("settings.comp.badge.error"), variant: "destructive", icon: CircleAlertIcon, tip: item.error }
  if (!item.present) return { state: "missing", label: t("settings.comp.badge.missing"), variant: "secondary", icon: PackageIcon }
  if (item.update)
    return {
      state: "update",
      label: t("settings.comp.badge.update", { version: fmtVersion(item.latest) }),
      variant: "default",
      icon: ArrowUpRightIcon,
    }
  if (item.source === "manual" || item.source === "submodule")
    return { state: "custom", label: t("settings.comp.badge.custom"), variant: "secondary", icon: WrenchIcon, tip: t("settings.comp.customHint") }
  if (item.latest || item.version === item.pinned)
    return { state: "latest", label: t("settings.comp.badge.latest"), variant: "outline", icon: CircleCheckIcon }
  return { state: "installed", label: t("settings.comp.badge.installed"), variant: "outline", icon: CircleCheckIcon }
}

function StatusBadge({ name, status }: { name: string; status: Status }) {
  const Icon = status.icon
  const badge = (
    <Badge variant={status.variant}>
      {status.spin ? <Spinner data-icon="inline-start" /> : <Icon data-icon="inline-start" />}
      {status.label}
    </Badge>
  )
  return (
    <span data-testid={`settings-comp-status-${name}`} data-state={status.state} className="inline-flex">
      {status.tip ? (
        <Tooltip>
          <TooltipTrigger render={<span tabIndex={0} className="inline-flex" />}>{badge}</TooltipTrigger>
          <TooltipContent>{status.tip}</TooltipContent>
        </Tooltip>
      ) : (
        badge
      )}
    </span>
  )
}

function ComponentRow({ item }: { item: ComponentItem }) {
  const starting = useStore<View>(VIEW_KEY)?.starting ?? []
  const updatingAll = useStore<View>(VIEW_KEY)?.updatingAll
  const busy = item.busy || starting.includes(item.name)
  const status = statusOf(item, busy)
  const version = item.version ? fmtVersion(item.version) : item.present ? t("settings.comp.versionUnknown") : "—"
  return (
    <TableRow data-testid={`settings-comp-${item.name}`} data-state={status.state}>
      <TableCell>
        <div className="flex flex-col gap-0.5">
          <button
            type="button"
            className="flex w-fit items-center gap-1.5 font-medium underline-offset-4 hover:underline"
            data-testid={`settings-comp-link-${item.name}`}
            onClick={() => void api("open_url", item.repo).catch(() => {})}
          >
            {item.title}
            <ExternalLinkIcon className="size-3 text-muted-foreground" />
          </button>
          {item.version !== item.pinned && (
            <span className="text-xs text-muted-foreground" data-testid={`settings-comp-pinned-${item.name}`}>
              {t("settings.comp.pinnedNote", { version: fmtVersion(item.pinned) })}
            </span>
          )}
          {item.check_error && (
            <span className="text-xs text-muted-foreground" data-testid={`settings-comp-checkerr-${item.name}`}>
              {t("settings.comp.checkError", { error: item.check_error })}
            </span>
          )}
        </div>
      </TableCell>
      <TableCell className="font-mono text-muted-foreground" data-testid={`settings-comp-version-${item.name}`}>
        {version}
      </TableCell>
      <TableCell>
        <StatusBadge name={item.name} status={status} />
      </TableCell>
      <TableCell>
        <div className="flex justify-end gap-2">
          {!item.present && (
            <Button
              size="xs"
              data-testid={`settings-comp-install-${item.name}`}
              disabled={busy}
              onClick={() => void installComponent(item, "pinned")}
            >
              <DownloadIcon data-icon="inline-start" />
              {t("settings.comp.install")}
            </Button>
          )}
          {item.update && (
            <Button
              size="xs"
              data-testid={`settings-comp-update-${item.name}`}
              disabled={busy || !!updatingAll}
              onClick={() => void updateOne(item)}
            >
              <DownloadIcon data-icon="inline-start" />
              {t("settings.comp.updateTo", { version: fmtVersion(item.latest) })}
            </Button>
          )}
          {item.present && (
            <Tooltip>
              <TooltipTrigger
                render={
                  <Button
                    variant="outline"
                    size="icon-xs"
                    data-testid={`settings-comp-reinstall-${item.name}`}
                    aria-label={t("settings.comp.reinstall")}
                    disabled={busy || !!updatingAll}
                    onClick={() => void installComponent(item, "pinned")}
                  />
                }
              >
                <RotateCcwIcon />
              </TooltipTrigger>
              <TooltipContent>{t("settings.comp.reinstallHint", { version: fmtVersion(item.pinned) })}</TooltipContent>
            </Tooltip>
          )}
        </div>
      </TableCell>
    </TableRow>
  )
}

// --- карточка -------------------------------------------------------------------

export function ComponentsCard() {
  const hub = useStore<ComponentsState>("components")
  const { checking, updatingAll, starting, last } = useStore<View>(VIEW_KEY) ?? EMPTY
  const data = merged(hub, last)
  const items = data?.items ?? []
  const anyBusy = items.some((i) => i.busy) || starting.length > 0
  const hasUpdate = items.some((i) => i.update)
  const time = data?.checked_at
    ? new Date(data.checked_at * 1000).toLocaleTimeString("ru-RU", { hour: "2-digit", minute: "2-digit" })
    : null
  return (
    <Card data-testid="settings-components">
      <CardHeader className="flex flex-row flex-wrap items-start justify-between gap-3">
        <div className="flex min-w-0 max-w-2xl flex-col gap-1">
          <CardTitleIcon icon={PuzzleIcon}>{t("settings.comp.title")}</CardTitleIcon>
          <CardDescription>{t("settings.comp.desc")}</CardDescription>
          <CardDescription data-testid="settings-comp-checked">
            {time ? t("settings.comp.checkedAt", { time }) : t("settings.comp.never")}
          </CardDescription>
        </div>
        <CardAction className="flex max-w-full flex-wrap gap-2">
          <Button variant="outline" size="sm" data-testid="settings-comp-check" disabled={checking} onClick={() => void checkComponents()}>
            {checking ? <Spinner data-icon="inline-start" /> : <RefreshCwIcon data-icon="inline-start" />}
            {t("settings.check")}
          </Button>
          {hasUpdate && (
            <Button
              size="sm"
              data-testid="settings-comp-update-all"
              disabled={updatingAll || anyBusy}
              onClick={() => void updateAll(items)}
            >
              {updatingAll ? <Spinner data-icon="inline-start" /> : <DownloadIcon data-icon="inline-start" />}
              {t("settings.comp.updateAll")}
            </Button>
          )}
        </CardAction>
      </CardHeader>
      <CardContent>
        {!data ? (
          <Skeleton className="h-32 w-full" />
        ) : (
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>{t("settings.src.col.name")}</TableHead>
                <TableHead>{t("settings.src.col.version")}</TableHead>
                <TableHead>{t("settings.src.col.status")}</TableHead>
                <TableHead />
              </TableRow>
            </TableHeader>
            <TableBody>
              {items.map((item) => (
                <ComponentRow key={item.name} item={item} />
              ))}
            </TableBody>
          </Table>
        )}
      </CardContent>
    </Card>
  )
}
