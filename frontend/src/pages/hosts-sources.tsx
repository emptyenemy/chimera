/* Источники hosts по ссылке: встроенный набор Flowseal и свои https-файлы формата hosts.
   Включать можно несколько сразу — переключатель «Применять записи» остаётся на странице
   Hosts, а здесь то, что касается самого файла: сверка со ссылкой, обновление, автообновление
   и удаление своего источника. Ответы команд заменяют строку источника в кэше обзора. */

import { useState } from "react"
import { CircleAlertIcon, CircleCheckIcon, CircleHelpIcon, DownloadIcon, LinkIcon, PlusIcon, RefreshCwIcon, Trash2Icon, TriangleAlertIcon } from "lucide-react"

import { Alert, AlertDescription } from "@/components/ui/alert"
import { Badge } from "@/components/ui/badge"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Field, FieldContent, FieldDescription, FieldGroup, FieldLabel } from "@/components/ui/field"
import { Input } from "@/components/ui/input"
import { Separator } from "@/components/ui/separator"
import { Spinner } from "@/components/ui/spinner"
import { Switch } from "@/components/ui/switch"
import { api } from "@/lib/bridge"
import { confirmDialog } from "@/lib/dialogs"
import { fmtNum } from "@/lib/format"
import { t } from "@/lib/i18n"
import { notify } from "@/lib/notify"
import { optimistic } from "@/lib/store"
import {
  OVERVIEW_KEY,
  agoText,
  freshness,
  loadOverview,
  replaceProvider,
  type Overview,
  type Provider,
  type SourceUpdate,
} from "@/pages/hosts-data"

const msg = (e: unknown) => (e instanceof Error ? e.message : String(e))

// --- бейдж актуальности -----------------------------------------------------------

export function FreshBadge({ p }: { p: Provider }) {
  const state = freshness(p)
  const check = p.source?.check
  let badge
  if (state === "fresh")
    badge = (
      <Badge variant="outline" className="text-success">
        <CircleCheckIcon data-icon="inline-start" />
        {t("hosts.src.fresh")}
      </Badge>
    )
  else if (state === "changed" && check)
    badge = (
      <Badge variant="secondary" className="text-warning">
        <TriangleAlertIcon data-icon="inline-start" />
        {t("hosts.src.changed", { added: fmtNum(check.added), removed: fmtNum(check.removed) })}
      </Badge>
    )
  else
    badge = (
      <Badge variant="outline" className="text-muted-foreground">
        <CircleHelpIcon data-icon="inline-start" />
        {t("hosts.src.unknown")}
      </Badge>
    )
  return (
    <span className="inline-flex" data-testid={`hosts-fresh-${p.id}`} data-state={state}>
      {badge}
    </span>
  )
}

// --- панель источника ---------------------------------------------------------------

export function SourcePanel({ provider: p, onDeleted }: { provider: Provider; onDeleted: () => void }) {
  const [busy, setBusy] = useState<"check" | "update" | "delete" | null>(null)
  const check = p.source?.check

  const verify = async () => {
    setBusy("check")
    try {
      const res = await api<Provider>("hosts_source_check", p.id)
      replaceProvider(res)
      const c = res.source?.check
      if (freshness(res) === "fresh") notify.success(t("hosts.src.checkFresh", { name: p.name }))
      else if (c) notify.info(t("hosts.src.checkChanged", { name: p.name, added: fmtNum(c.added), removed: fmtNum(c.removed) }))
    } catch (e) {
      notify.error(t("hosts.src.checkFailed"), msg(e))
    } finally {
      setBusy(null)
    }
  }

  const update = async () => {
    setBusy("update")
    try {
      const { changed, applied, ...res } = await api<SourceUpdate>("hosts_source_update", p.id)
      replaceProvider(res)
      if (!changed) notify.info(t("hosts.src.updateSame", { name: p.name }))
      else if (applied) notify.success(t("hosts.src.updateApplied", { name: p.name }))
      else notify.success(t("hosts.src.updateStored", { name: p.name }))
    } catch (e) {
      notify.error(t("hosts.src.updateFailed"), msg(e))
    } finally {
      setBusy(null)
    }
  }

  const setAuto = (value: boolean) =>
    void optimistic(
      OVERVIEW_KEY,
      (v) => ({ providers: ((v as Overview | undefined)?.providers ?? []).map((x) => (x.id === p.id ? { ...x, auto: value } : x)) }),
      () => api("hosts_source_set_auto", p.id, value),
      { applyResult: false, errorTitle: t("hosts.src.autoFailed") }
    ).catch(() => {})

  const remove = async () => {
    const ok = await confirmDialog({
      title: t("hosts.src.deleteTitle", { name: p.name }),
      description: t("hosts.src.deleteDesc"),
      confirmText: t("hosts.src.deleteConfirm"),
      destructive: true,
    })
    if (!ok) return
    setBusy("delete")
    try {
      await api("hosts_delete_provider", p.id)
      notify.success(t("hosts.src.deleted", { name: p.name }))
      onDeleted()
      await loadOverview()
    } catch (e) {
      notify.error(t("hosts.src.deleteFailed"), msg(e))
    } finally {
      setBusy(null)
    }
  }

  const copy = p.source?.copy
  return (
    <div className="flex flex-col gap-3" data-testid="hosts-source" data-source={p.id}>
      <Separator />
      <div className="flex flex-wrap items-center gap-2">
        <FreshBadge p={p} />
        <Badge variant="outline">{t(p.builtin ? "hosts.src.builtin" : "hosts.src.own")}</Badge>
        {copy && (
          <Badge variant="outline" data-testid="hosts-source-copy" data-copy={copy}>
            {t(copy === "fresh" ? "hosts.src.copyFresh" : "hosts.src.copyShipped")}
          </Badge>
        )}
      </div>
      {p.url && (
        <p className="font-mono text-xs break-all text-muted-foreground" data-testid="hosts-source-url">
          {p.url}
        </p>
      )}
      <p className="text-xs text-muted-foreground" data-testid="hosts-source-times">
        {check ? t("hosts.src.checkedAt", { time: agoText(check.checked_at) }) : t("hosts.src.neverChecked")}
        {p.source?.updated_at != null && ` · ${t("hosts.src.updatedAt", { time: agoText(p.source.updated_at) })}`}
        {check && ` · ${t("hosts.src.entries", { count: check.count, n: fmtNum(check.count) })}`}
      </p>
      <div className="flex flex-wrap gap-2">
        <Button variant="outline" size="sm" data-testid="hosts-source-check" disabled={busy !== null} onClick={() => void verify()}>
          {busy === "check" ? <Spinner data-icon="inline-start" /> : <RefreshCwIcon data-icon="inline-start" />}
          {t("hosts.src.check")}
        </Button>
        <Button size="sm" data-testid="hosts-source-update" disabled={busy !== null} onClick={() => void update()}>
          {busy === "update" ? <Spinner data-icon="inline-start" /> : <DownloadIcon data-icon="inline-start" />}
          {t("hosts.src.update")}
        </Button>
        {!p.builtin && (
          <Button variant="outline" size="sm" data-testid="hosts-source-delete" disabled={busy !== null} onClick={() => void remove()}>
            {busy === "delete" ? <Spinner data-icon="inline-start" /> : <Trash2Icon data-icon="inline-start" />}
            {t("hosts.src.delete")}
          </Button>
        )}
      </div>
      <Field orientation="horizontal">
        <FieldContent>
          <FieldLabel htmlFor="hosts-source-auto" className="font-normal">
            {t("hosts.src.auto")}
          </FieldLabel>
          <FieldDescription>{t("hosts.src.autoHint")}</FieldDescription>
        </FieldContent>
        <Switch id="hosts-source-auto" data-testid="hosts-source-auto" checked={!!p.auto} onCheckedChange={setAuto} />
      </Field>
    </div>
  )
}

// --- добавление источника по ссылке ----------------------------------------------------

export function AddSourceDialog({ onClose, onAdded }: { onClose: () => void; onAdded: (id: string) => void }) {
  const [name, setName] = useState("")
  const [url, setUrl] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const add = async () => {
    setBusy(true)
    setError(null)
    try {
      const res = await api<Provider>("hosts_source_add", name.trim(), url.trim())
      notify.success(t("hosts.add.done", { name: res.name }))
      await loadOverview()
      onAdded(res.id)
      onClose()
    } catch (e) {
      setError(msg(e))
      setBusy(false)
    }
  }

  const ready = !!name.trim() && !!url.trim()
  return (
    <Dialog open onOpenChange={(open) => !open && !busy && onClose()}>
      <DialogContent data-testid="hosts-add-dialog" className="sm:max-w-md">
        <DialogHeader>
          <DialogTitle>{t("hosts.add.title")}</DialogTitle>
          <DialogDescription>{t("hosts.add.desc")}</DialogDescription>
        </DialogHeader>
        <FieldGroup>
          <Field>
            <FieldLabel htmlFor="hosts-add-name">{t("hosts.add.name")}</FieldLabel>
            <Input
              id="hosts-add-name"
              data-testid="hosts-add-name"
              value={name}
              maxLength={80}
              autoComplete="off"
              onChange={(e) => {
                setName(e.target.value)
                setError(null)
              }}
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="hosts-add-url">{t("hosts.add.url")}</FieldLabel>
            <Input
              id="hosts-add-url"
              data-testid="hosts-add-url"
              className="font-mono"
              value={url}
              inputMode="url"
              autoComplete="off"
              spellCheck={false}
              placeholder="https://example.com/hosts"
              onChange={(e) => {
                setUrl(e.target.value)
                setError(null)
              }}
              onKeyDown={(e) => {
                if (e.key === "Enter" && ready && !busy) void add()
              }}
            />
            <FieldDescription>{t("hosts.add.urlHint")}</FieldDescription>
          </Field>
          {error && (
            <Alert variant="destructive" data-testid="hosts-add-error">
              <CircleAlertIcon />
              <AlertDescription>{error}</AlertDescription>
            </Alert>
          )}
        </FieldGroup>
        <DialogFooter>
          <Button variant="outline" disabled={busy} onClick={onClose}>
            {t("common.cancel")}
          </Button>
          <Button data-testid="hosts-add-submit" disabled={busy || !ready} onClick={() => void add()}>
            {busy ? <Spinner data-icon="inline-start" /> : <PlusIcon data-icon="inline-start" />}
            {t("hosts.add.submit")}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}

export function AddSourceButton({ onClick }: { onClick: () => void }) {
  return (
    <Button variant="ghost" size="sm" data-testid="hosts-add-source" onClick={onClick}>
      <LinkIcon data-icon="inline-start" />
      {t("hosts.add.button")}
    </Button>
  )
}
