import { useEffect, useState } from "react"
import { SearchIcon, ShieldIcon } from "lucide-react"
import { Button } from "@/components/ui/button"
import { Input } from "@/components/ui/input"
import { Card, CardContent } from "@/components/ui/card"
import { currentLocale } from "@/lib/i18n"
import { api } from "@/lib/bridge"
import { notify } from "@/lib/notify"
import { store, useStore } from "@/lib/store"
import { LISTS_KEY, setTransport, type ListInfo } from "./lists-data"

interface Service {
  name: string
  local?: boolean
  domains: string[]
  networks?: string[]
}

export function ServiceSearch({
  open,
  reload,
}: {
  open: (s: string) => void
  reload: () => Promise<void>
}) {
  const en = currentLocale() === "en"
  const [query, search] = useState("")
  const [results, set] = useState<Service[]>([])
  const [busy, lock] = useState(false)
  const [message, tell] = useState("")
  const lists = useStore<ListInfo[]>(LISTS_KEY)
  const selected = useStore<{ lists?: string[] }>("winws")?.lists
  const direct = useStore<{ direct_lists?: string[] }>("proxy")?.direct_lists
  useEffect(() => {
    if (query.trim().length < 2) return
    let alive = true
    const timer = setTimeout(
      () =>
        void api<Service[]>("lists_find", query.trim())
          .then((rows) => {
            if (!alive) return
            set(rows)
            tell(
              rows.length
                ? ""
                : en
                  ? "No match. Try a domain or record DNS requests."
                  : "Ничего не найдено. Попробуйте домен или запись DNS."
            )
          })
          .catch((e) => {
            if (alive) tell(String(e))
          }),
      180
    )
    return () => {
      alive = false
      clearTimeout(timer)
    }
  }, [query, en])
  function change(text: string) {
    search(text)
    set([])
    tell("")
  }
  async function applyService(row: Service, attach: boolean) {
    lock(true)
    try {
      if (!row.local) {
        await api("lists_import_service", row.name)
        await reload()
      }
      open(row.name)
      change("")
      if (attach) {
        await setTransport(row.name, "winws", true, { notifyInfo: false })
        if (store.get<{ lists: string[] }>("winws")?.lists?.includes(row.name))
          notify.success(
            en ? "Added to zapret" : "Список подключён к zapret",
            row.name
          )
      }
    } catch (e) {
      tell(String(e))
    } finally {
      lock(false)
    }
  }
  return (
    <Card size="sm">
      <CardContent className="grid gap-3">
        <div className="relative">
          <SearchIcon className="absolute top-1/2 left-3 size-4 -translate-y-1/2 text-muted-foreground" />
          <Input
            className="pl-9"
            data-testid="service-search"
            value={query}
            maxLength={120}
            disabled={busy}
            onChange={(e) => change(e.target.value)}
            aria-label={en ? "Find a service" : "Найти сервис"}
            placeholder={
              en
                ? "Find service domains · WhatsApp, Discord…"
                : "Найти домены сервиса · Ватсап, Discord…"
            }
          />
        </div>
        {message && (
          <p role="status" className="text-sm text-muted-foreground">
            {message}
          </p>
        )}
        {results.length > 0 && (
          <div className="grid max-h-80 gap-3 overflow-auto">
            {results.map((row) => {
              const conflict =
                !row.local &&
                lists?.some(
                  (l) => l.name.toLowerCase() === row.name.toLowerCase()
                )
              const active = selected?.includes(row.name)
              const bypass = direct?.includes(row.name)
              return (
                <div
                  key={row.name + String(row.local)}
                  className="flex flex-wrap items-center justify-between gap-2 border-t pt-3"
                >
                  <details className="min-w-0 flex-1 basis-52 text-sm">
                    <summary className="cursor-pointer font-medium">
                      {row.name} · {row.domains.length}{" "}
                      <span className="text-muted-foreground">
                        {row.local ? (en ? "My lists" : "Мои списки") : "v2fly"}
                      </span>
                    </summary>
                    <div className="mt-1 max-h-40 overflow-auto font-mono text-xs break-all whitespace-pre-line select-text">
                      {[...row.domains, ...(row.networks ?? [])].join("\n")}
                    </div>
                  </details>
                  {conflict ? (
                    <span className="text-xs text-muted-foreground">
                      {en ? "Local list kept" : "Есть свой список"}
                    </span>
                  ) : (
                    <div className="flex flex-wrap gap-2">
                      <Button
                        size="sm"
                        variant="outline"
                        disabled={busy}
                        onClick={() => void applyService(row, false)}
                      >
                        {row.local
                          ? en
                            ? "Open"
                            : "Открыть"
                          : en
                            ? "Import"
                            : "Импортировать"}
                      </Button>
                      <Button
                        size="sm"
                        disabled={
                          busy ||
                          !lists ||
                          !selected ||
                          active ||
                          bypass ||
                          !row.domains.length
                        }
                        onClick={() => void applyService(row, true)}
                      >
                        <ShieldIcon />
                        {bypass
                          ? en
                            ? "Always direct"
                            : "Всегда напрямую"
                          : active
                            ? en
                              ? "In zapret"
                              : "Уже в zapret"
                            : en
                              ? "Add to zapret"
                              : "Добавить в zapret"}
                      </Button>
                    </div>
                  )}
                </div>
              )
            })}
            <p className="text-xs text-muted-foreground">
              {en
                ? "Select a name to preview the list. Rules include subdomains. Adding a list does not start the engine."
                : "Нажмите на название, чтобы увидеть адреса. Правила охватывают поддомены. Подключение списка не запускает движок."}
            </p>
          </div>
        )}
      </CardContent>
    </Card>
  )
}
