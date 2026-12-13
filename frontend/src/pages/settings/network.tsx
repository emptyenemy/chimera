import { useEffect, useState } from "react"
import { invoke } from "@tauri-apps/api/core"
import { Copy, Smartphone } from "lucide-react"
import { Button } from "@/components/ui/button"
import { Card, CardTitle, CardHeader, CardContent } from "@/components/ui/card"
import { Switch } from "@/components/ui/switch"
import { FieldDescription } from "@/components/ui/field"
import { QrCode } from "@/pages/telegram/qr-dialog"
import { currentLocale } from "@/lib/i18n"
import { notify } from "@/lib/notify"

type Access = { addresses: string[]; url: string | null }
function command(action: "status" | "start" | "stop", address?: string) {
  return invoke<Access>("local_access", { action, address: address ?? null })
}

export function NetworkCard() {
  const [state, setState] = useState<Access>()
  const [selected, select] = useState("")
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState("")
  const en = currentLocale() === "en"
  const title = en ? "Local network access" : "Доступ по локальной сети"
  const ip = selected || state?.addresses[0]
  useEffect(() => {
    let live = true
    void command("status").then(
      (v) => {
        if (live) setState(v)
      },
      (e) => {
        if (live) setError(String(e))
      }
    )
    return () => {
      live = false
    }
  }, [])
  const toggle = async (on: boolean) => {
    if (busy) return
    setBusy(true)
    setError("")
    try {
      setState(await command(on ? "start" : "stop", on ? ip : undefined))
    } catch (e) {
      setError(String(e))
    } finally {
      setBusy(false)
    }
  }
  const copy = async () => {
    if (!state?.url) return
    try {
      await navigator.clipboard.writeText(state.url)
      notify.success(en ? "Link copied" : "Ссылка скопирована")
    } catch {
      setError(
        en
          ? "Select and copy the link manually"
          : "Выделите ссылку и скопируйте вручную"
      )
    }
  }
  return (
    <Card data-testid="lan-access">
      <CardHeader className="flex items-center justify-between gap-3">
        <CardTitle className="flex items-center gap-2">
          <Smartphone className="size-4" />
          {title}
        </CardTitle>
        <Switch
          aria-label={title}
          data-testid="lan-switch"
          checked={Boolean(state?.url)}
          disabled={busy || (!ip && !state?.url)}
          onCheckedChange={(v) => void toggle(v)}
        />
      </CardHeader>
      <CardContent className="grid gap-3">
        <FieldDescription>
          {en
            ? "Open Chimera on your phone or another computer on the same Wi-Fi. Anyone with this link can control modules. Use only on trusted networks. HTTP traffic is unencrypted."
            : "Откройте Chimera на телефоне или другом ПК в той же сети. По ссылке можно управлять модулями. Включайте только в доверенной сети, трафик HTTP не шифруется."}
        </FieldDescription>
        {state && !state.addresses.length && (
          <FieldDescription>
            {en
              ? "Connect to a local network."
              : "Подключитесь к локальной сети."}
          </FieldDescription>
        )}
        {state && !state.url && state.addresses.length > 1 && (
          <select
            aria-label={en ? "Network address" : "Адрес в сети"}
            className="w-fit rounded-md border bg-background px-2 py-1 text-sm"
            value={ip}
            onChange={(e) => select(e.target.value)}
          >
            {state.addresses.map((s) => (
              <option key={s}>{s}</option>
            ))}
          </select>
        )}
        {state?.url && (
          <div className="flex flex-wrap items-center gap-5">
            <div className="w-44">
              <QrCode text={state.url} label={title} />
            </div>
            <div className="grid min-w-0 flex-1 basis-52 gap-3">
              <span className="text-sm">
                {en
                  ? "Scan this QR code or copy the link. Turning access off closes all sessions."
                  : "Сканируйте QR-код камерой или скопируйте ссылку. Выключение доступа завершит все подключения."}
              </span>
              <input
                readOnly
                aria-label={en ? "Access link" : "Ссылка для доступа"}
                type="text"
                className="min-w-0 rounded-md border bg-background p-2 font-mono text-xs select-all"
                value={state.url}
                onFocus={(e) => e.target.select()}
              />
              <Button className="w-fit" size="sm" onClick={() => void copy()}>
                <Copy />
                {en ? "Copy link" : "Копировать ссылку"}
              </Button>
            </div>
          </div>
        )}
        {error && (
          <p role="alert" className="text-sm text-destructive">
            {error}
          </p>
        )}
      </CardContent>
    </Card>
  )
}
