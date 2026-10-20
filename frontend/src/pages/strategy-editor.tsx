/* Редактор своей стратегии: имя, описание, формат (zapret1 / zapret2) и текст — по одному
   аргументу на строку. Создать можно пустую, копией выбранной или импортом чужого .bat
   (winws1). Проверка гоняет текст через `--dry-run` самого движка и ничего не запускает;
   сохраняется только своя стратегия, встроенную можно лишь скопировать. */

import { useEffect, useState } from "react"
import { CircleAlertIcon, CircleCheckIcon, FileInputIcon, SaveIcon, ScanSearchIcon, Trash2Icon } from "lucide-react"

import { Alert, AlertDescription, AlertTitle } from "@/components/ui/alert"
import { Button } from "@/components/ui/button"
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "@/components/ui/dialog"
import { Field, FieldDescription, FieldGroup, FieldLabel, FieldTitle } from "@/components/ui/field"
import { Input } from "@/components/ui/input"
import { Skeleton } from "@/components/ui/skeleton"
import { Spinner } from "@/components/ui/spinner"
import { Textarea } from "@/components/ui/textarea"
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group"
import { api } from "@/lib/bridge"
import { t } from "@/lib/i18n"
import { notify } from "@/lib/notify"
import { checkEngine, deleteStrategy, ENGINES, type Engine, type StrategyCheck, type StrategyDoc } from "@/pages/strategies-data"

const msg = (e: unknown) => (e instanceof Error ? e.message : String(e))

/** С чем открыть редактор: пустая, импорт, копия выбранной или правка своей. */
export type EditorInit =
  | { kind: "new" }
  | { kind: "import" }
  | { kind: "copy"; id: string }
  | { kind: "edit"; id: string }

export function StrategyEditor({
  init,
  engine,
  onClose,
  onSaved,
  onDeleted,
}: {
  init: EditorInit
  engine: Engine | undefined
  onClose: () => void
  onSaved: (id: string) => void
  onDeleted: (id: string) => void
}) {
  const source = init.kind === "copy" || init.kind === "edit" ? init.id : null
  const [loading, setLoading] = useState(source !== null)
  const id = init.kind === "edit" ? init.id : null
  const [name, setName] = useState("")
  const [desc, setDesc] = useState("")
  const [format, setFormat] = useState<Engine>("zapret1")
  const [text, setText] = useState("")
  const [importing, setImporting] = useState(init.kind === "import")
  const [importText, setImportText] = useState("")
  const [busy, setBusy] = useState<"import" | "check" | "save" | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [check, setCheck] = useState<StrategyCheck | null>(null)

  useEffect(() => {
    if (source === null) return
    let stale = false
    api<StrategyDoc>("winws_strategy_get", source)
      .then((doc) => {
        if (stale) return
        setName(init.kind === "copy" ? t("strat.edit.copyName", { name: doc.name }) : doc.name)
        setDesc(doc.desc)
        setFormat(doc.format)
        setText(doc.text)
        setLoading(false)
      })
      .catch((e) => {
        if (stale) return
        notify.error(t("strat.edit.loadFailed"), msg(e))
        onClose()
      })
    return () => {
      stale = true
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [source])

  const touch = () => {
    setCheck(null)
    setError(null)
  }

  const runImport = async () => {
    setBusy("import")
    setError(null)
    try {
      const res = await api<{ format: Engine; text: string }>("winws_strategy_import", importText)
      setText(res.text)
      setFormat(res.format)
      setCheck(null)
      setImporting(false)
      setImportText("")
    } catch (e) {
      setError(msg(e))
    } finally {
      setBusy(null)
    }
  }

  const runCheck = async () => {
    setBusy("check")
    setError(null)
    setCheck(null)
    try {
      setCheck(await api<StrategyCheck>("winws_strategy_check", text, format, checkEngine(format, engine)))
    } catch (e) {
      setError(msg(e))
    } finally {
      setBusy(null)
    }
  }

  const save = async () => {
    setBusy("save")
    setError(null)
    try {
      const res = await api<StrategyDoc>("winws_strategy_save", id, name, desc, format, text)
      if (res.warning) notify.warning(t("strat.edit.savedWarn", { name: res.name }), res.warning)
      else notify.success(t("strat.edit.saved", { name: res.name }))
      onSaved(res.id)
      onClose()
    } catch (e) {
      setError(msg(e))
      setBusy(null)
    }
  }

  const remove = async () => {
    if (!id) return
    if (await deleteStrategy(id, name)) {
      onDeleted(id)
      onClose()
    }
  }

  const empty = !text.trim()
  const disabled = loading || busy !== null

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogContent data-testid="strat-edit" className="sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{t(id ? "strat.edit.titleEdit" : "strat.edit.titleNew")}</DialogTitle>
          <DialogDescription>{t("strat.edit.desc")}</DialogDescription>
        </DialogHeader>
        <div className="-mx-1 max-h-[58vh] overflow-y-auto px-1" data-testid="strat-edit-body">
          {loading ? (
            <div className="flex flex-col gap-3">
              <Skeleton className="h-9 w-full" />
              <Skeleton className="h-9 w-full" />
              <Skeleton className="h-40 w-full" />
            </div>
          ) : (
            <FieldGroup>
              <Field>
                <FieldLabel htmlFor="strat-edit-name">{t("strat.edit.name")}</FieldLabel>
                <Input
                  id="strat-edit-name"
                  data-testid="strat-edit-name"
                  value={name}
                  maxLength={80}
                  onChange={(e) => {
                    setName(e.target.value)
                    setError(null)
                  }}
                />
              </Field>
              <Field>
                <FieldLabel htmlFor="strat-edit-desc">{t("strat.edit.descLabel")}</FieldLabel>
                <Input
                  id="strat-edit-desc"
                  data-testid="strat-edit-desc"
                  value={desc}
                  maxLength={200}
                  onChange={(e) => setDesc(e.target.value)}
                />
              </Field>
              <Field>
                <FieldTitle id="strat-edit-format-label">{t("strat.edit.format")}</FieldTitle>
                <ToggleGroup
                  variant="outline"
                  size="sm"
                  aria-labelledby="strat-edit-format-label"
                  value={[format]}
                  onValueChange={(v) => {
                    if (!v[0]) return
                    setFormat(v[0] as Engine)
                    touch()
                  }}
                >
                  {[...ENGINES].reverse().map((e) => (
                    <ToggleGroupItem
                      key={e}
                      value={e}
                      data-testid={`strat-edit-format-${e}`}
                      className="aria-pressed:bg-primary aria-pressed:text-primary-foreground aria-pressed:hover:bg-primary/90"
                    >
                      {e}
                    </ToggleGroupItem>
                  ))}
                </ToggleGroup>
                <FieldDescription className="group-has-data-horizontal/field:text-wrap">
                  {t(format === "zapret1" ? "strat.edit.format1" : "strat.edit.format2")}
                </FieldDescription>
              </Field>
              <Field>
                <div className="flex flex-wrap items-center justify-between gap-2">
                  <FieldLabel htmlFor="strat-edit-text">{t("strat.edit.text")}</FieldLabel>
                  <Button
                    variant="outline"
                    size="xs"
                    data-testid="strat-edit-import-toggle"
                    disabled={disabled}
                    onClick={() => setImporting((v) => !v)}
                  >
                    <FileInputIcon data-icon="inline-start" />
                    {t("strat.edit.import")}
                  </Button>
                </div>
                {importing && (
                  <div className="flex flex-col gap-2 rounded-lg border bg-muted/30 p-3" data-testid="strat-edit-import">
                    <FieldDescription>{t("strat.edit.importDesc")}</FieldDescription>
                    <Textarea
                      data-testid="strat-edit-import-text"
                      aria-label={t("strat.edit.import")}
                      className="max-h-48 min-h-24 overflow-y-auto font-mono text-xs md:text-xs"
                      spellCheck={false}
                      placeholder={t("strat.edit.importPlaceholder")}
                      value={importText}
                      onChange={(e) => {
                        setImportText(e.target.value)
                        setError(null)
                      }}
                    />
                    <div className="flex justify-end">
                      <Button
                        size="sm"
                        data-testid="strat-edit-import-run"
                        disabled={disabled || !importText.trim()}
                        onClick={() => void runImport()}
                      >
                        {busy === "import" ? <Spinner data-icon="inline-start" /> : <FileInputIcon data-icon="inline-start" />}
                        {t("strat.edit.importRun")}
                      </Button>
                    </div>
                  </div>
                )}
                <Textarea
                  id="strat-edit-text"
                  data-testid="strat-edit-text"
                  className="max-h-80 min-h-40 overflow-y-auto font-mono text-xs md:text-xs"
                  spellCheck={false}
                  placeholder={"--filter-tcp=443\n--dpi-desync=fake"}
                  value={text}
                  onChange={(e) => {
                    setText(e.target.value)
                    touch()
                  }}
                />
                <FieldDescription>{t("strat.edit.textHint")}</FieldDescription>
              </Field>
              {check && (
                <Alert
                  data-testid="strat-edit-check"
                  data-state={check.ok ? "ok" : "error"}
                  variant={check.ok ? "default" : "destructive"}
                >
                  {check.ok ? <CircleCheckIcon className="text-success" /> : <CircleAlertIcon />}
                  <AlertTitle>
                    {check.ok ? t("strat.edit.checkOk", { engine: check.engine }) : t("strat.edit.checkFail", { engine: check.engine })}
                  </AlertTitle>
                  <AlertDescription>
                    {check.translated && <p>{t("strat.edit.checkTranslated", { engine: check.engine })}</p>}
                    {check.message && <p className="font-mono text-xs break-words">{check.message}</p>}
                  </AlertDescription>
                </Alert>
              )}
              {error && (
                <Alert variant="destructive" data-testid="strat-edit-error">
                  <CircleAlertIcon />
                  <AlertDescription>{error}</AlertDescription>
                </Alert>
              )}
            </FieldGroup>
          )}
        </div>
        <DialogFooter className="sm:justify-between">
          <div>
            {id && (
              <Button variant="outline" data-testid="strat-edit-delete" disabled={disabled} onClick={() => void remove()}>
                <Trash2Icon data-icon="inline-start" />
                {t("strat.del.button")}
              </Button>
            )}
          </div>
          <div className="flex flex-wrap justify-end gap-2">
            <Button variant="outline" data-testid="strat-edit-check-run" disabled={disabled || empty} onClick={() => void runCheck()}>
              {busy === "check" ? <Spinner data-icon="inline-start" /> : <ScanSearchIcon data-icon="inline-start" />}
              {t("strat.edit.check")}
            </Button>
            <Button data-testid="strat-edit-save" disabled={disabled || empty || !name.trim()} onClick={() => void save()}>
              {busy === "save" ? <Spinner data-icon="inline-start" /> : <SaveIcon data-icon="inline-start" />}
              {t("strat.edit.save")}
            </Button>
          </div>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
