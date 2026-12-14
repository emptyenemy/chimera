import { lazy, Suspense, useEffect, useRef, useState } from "react"
import {
  ArrowDown,
  ArrowRight,
  ArrowUpRight,
  Check,
  ChevronDown,
  Clipboard,
  Code2,
  Download,
  Globe,
  Languages,
  ListChecks,
  Menu,
  Network,
  Radio,
  Shield,
  SlidersHorizontal,
  Terminal,
  X,
} from "lucide-react"
import { Button } from "@/components/ui/button"
import { Preview } from "./Preview"
import {
  Collapsible,
  CollapsibleContent,
  CollapsibleTrigger,
} from "@/components/ui/collapsible"
import { releaseNotes } from "@/lib/release-notes"
import { Guardian } from "./Guardian"

const ReleaseNotes = lazy(() =>
  import("@/components/app/release-notes")
    .then(({ ReleaseNotes }) => ({ default: ReleaseNotes }))
    .catch(() => ({
      default: ({ children }: { children: string }) => (
        <p className="whitespace-pre-wrap">{children}</p>
      ),
    }))
)

const repo = "https://github.com/emptyenemy/chimera"
const releases = `${repo}/releases/latest`
const rustDocs = `${repo}/blob/main/docs/RUST.md`
const en = document.documentElement.lang === "en"
const rootUrl = new URL(en ? "../" : "./", window.location.href)
const assetUrl = (name: string) => new URL(name, rootUrl).href
const t = (ru: string, english: string) => (en ? english : ru)

const nav = [
  ["features", t("Возможности", "Features")],
  ["download", t("Скачать", "Download")],
  ["agents", t("Для агентов", "For agents")],
  ["news", t("Что нового", "What’s new")],
  ["faq", "FAQ"],
]

const tools = [
  {
    icon: Shield,
    title: "zapret",
    text: t(
      "В Windows и Linux можно выбрать zapret2 или zapret1. На Mac работают профили ZapretMac.",
      "Choose zapret2 or zapret1 on Windows and Linux. On Mac, use dedicated ZapretMac profiles."
    ),
  },
  {
    icon: Network,
    title: t("Прокси", "Proxy"),
    text: t(
      "Вставьте ссылку или подписку для sing-box. Выберите режим PAC или TUN и укажите, какие сайты пускать через прокси.",
      "Paste a sing-box link or subscription. Choose PAC or TUN mode and decide which sites use the proxy."
    ),
  },
  {
    icon: Radio,
    title: "Telegram",
    text: t(
      "Запустите локальный MTProto-прокси на базе tg-ws-proxy. Откройте ссылку из Chimera, чтобы подключить Telegram.",
      "Start a local MTProto proxy powered by tg-ws-proxy. Open the link in Chimera to connect Telegram."
    ),
  },
  {
    icon: Globe,
    title: "Hosts + DNS",
    text: t(
      "Сравните время ответа DNS-серверов. Выберите провайдера hosts или подключите свой файл по ссылке.",
      "Compare DNS response times. Pick a hosts provider or add your own file by URL."
    ),
  },
  {
    icon: ListChecks,
    title: t("Диагностика", "Diagnostics"),
    text: t(
      "Проверьте доступность сайта и разберите его маршрут. Команда chimera explain покажет, какие правила сработали.",
      "Check whether a site is reachable. Run chimera explain to see which rules determined its route."
    ),
  },
  {
    icon: SlidersHorizontal,
    title: t("Снимки настроек", "Snapshots"),
    text: t(
      "Сохраните рабочую конфигурацию. Перед восстановлением можно сравнить снимок с текущими настройками.",
      "Save a working configuration. Compare a snapshot with your current settings before restoring it."
    ),
  },
]

const editions = [
  {
    id: "windows",
    title: "Windows",
    suffix: "windows-x86_64.zip",
    text: t(
      "Windows 10 и 11 · x64. Распакуйте ZIP и запустите Chimera.exe. Нужен WebView2.",
      "Windows 10 and 11 · x64. Extract the ZIP and open Chimera.exe. Requires WebView2."
    ),
  },
  {
    id: "linux",
    title: "Linux",
    suffix: "linux-x86_64.AppImage",
    text: t(
      "AppImage · x64. Разрешите запуск файла в его свойствах. На GitHub также доступен ZIP.",
      "AppImage · x64. Mark the file as executable in its properties. A ZIP is also available on GitHub."
    ),
  },
  {
    id: "mac",
    title: "macOS",
    suffix: "macos-arm64.app.zip",
    text: t(
      "macOS 14+ · Apple Silicon. Перенесите Chimera.app в «Программы». Сборка без заверения Apple.",
      "macOS 14+ · Apple Silicon. Move Chimera.app to Applications. This build is not notarized by Apple."
    ),
  },
]
const platform = /Android|iPhone|iPad|Mobile/i.test(navigator.userAgent)
  ? undefined
  : editions.find(
      ({ id }) =>
        id ===
        (/Win/.test(navigator.platform)
          ? "windows"
          : /Mac/.test(navigator.platform)
            ? "mac"
            : /Linux/.test(navigator.platform)
              ? "linux"
              : "")
    )
function download(release: Release | null, suffix: string) {
  if (!release) return
  const version = release.tag_name.replace(/^v/, "")
  const find = (name: string) => release.assets.find((a) => a.name === name)
  return (
    find(`Chimera-${version}-${suffix}`) ??
    (version === "2.0.0" ? find(`Chimera-2.0.0-rust-${suffix}`) : undefined)
  )
}

const faqs = [
  [
    t("Как запустить Chimera?", "How do I start Chimera?"),
    t(
      "Скачайте сборку для своего компьютера и откройте приложение. На странице «Обзор» выберите «Настроить автоматически». Внешние движки загрузятся при первом запуске модуля. Для изменения системных настроек могут понадобиться права администратора.",
      "Download the build for your computer and open the app. Choose Auto-setup on the dashboard. External engines download when first needed. System changes may require administrator privileges."
    ),
  ],
  [
    t("Как подключить телефон?", "How do I connect a phone?"),
    t(
      "Подключитесь к той же домашней сети. На компьютере откройте «Настройки → Общее», включите доступ по локальной сети и сканируйте QR-код. По ссылке можно управлять модулями. Используйте её только в доверенной сети, HTTP не шифруется.",
      "Join the same home network. On your computer, open Settings → General, enable local network access and scan the QR code. The link allows module control. Only use it on a trusted network because HTTP traffic is unencrypted."
    ),
  ],
  [
    t("Как отменить пробные настройки?", "How can I undo a trial?"),
    t(
      "Включите стратегию, hosts или TUN на пробу. Если проверка сайтов не пройдёт или вы не подтвердите изменение вовремя, Chimera вернёт прежние настройки. К последней проверенной конфигурации можно вернуться кнопкой «Вернуть как работало».",
      "Try a strategy, hosts or TUN temporarily. If a site check fails or the confirmation timer expires, Chimera restores the previous settings. You can also restore the last verified configuration."
    ),
  ],
  [
    t("Как поделиться настройками?", "How can I share settings?"),
    t(
      "В настройках выберите разделы для экспорта в файл .chimera. Получатель сможет просмотреть изменения и выбрать нужные разделы. Ссылка прокси и секрет Telegram-прокси останутся у вас.",
      "In Settings, select the sections to export to a .chimera file. The recipient can preview the changes and choose which sections to import. Your proxy link and Telegram proxy secret stay with you."
    ),
  ],
  [
    t("Как управлять программой с клавиатуры?", "Can I use just the keyboard?"),
    t(
      "Запустите chimera tui. Стрелки или WASD перемещают курсор, Enter подтверждает выбор, Esc возвращает назад. Ctrl+S сохраняет правки в списке, Ctrl+E открывает разбор маршрута.",
      "Run chimera tui. Use the arrow keys or WASD to move, Enter to confirm and Esc to go back. Ctrl+S saves list edits and Ctrl+E opens the route inspector."
    ),
  ],
  [
    t("Что может делать агент?", "What can an agent do?"),
    t(
      "Агент с доступом к установленной Chimera может читать справку, проводить диагностику и управлять программой через CLI. Изменения hosts, DNS, TUN и запуск обхода требуют вашей прямой просьбы.",
      "An agent with access to your installation can read the docs, run diagnostics and control Chimera through the CLI. Changing hosts, DNS or TUN and starting bypass require your explicit request."
    ),
  ],
]

type Release = {
  tag_name: string
  html_url: string
  body: string | null
  assets: { name: string; browser_download_url: string; size: number }[]
}

function releaseVersion(release: Release | null) {
  return release?.tag_name || "v2.0.1"
}

function useRelease() {
  const [release, setRelease] = useState<Release | null>(null)
  useEffect(() => {
    const controller = new AbortController()
    fetch("https://api.github.com/repos/emptyenemy/chimera/releases/latest", {
      signal: controller.signal,
      headers: { Accept: "application/vnd.github+json" },
    })
      .then((r) => (r.ok ? r.json() : null))
      .then((data: Release | null) => {
        if (typeof data?.tag_name === "string" && Array.isArray(data.assets))
          setRelease(data)
      })
      // GitHub may rate-limit requests. Keep links to Releases usable without the API.
      .catch(() => {})
    return () => controller.abort()
  }, [])
  return release
}

function Header() {
  const [open, setOpen] = useState(false)
  const menu = useRef<HTMLButtonElement>(null)
  const sections = useRef<HTMLElement>(null)
  useEffect(() => {
    if (open)
      sections.current?.querySelector("a")?.focus({ preventScroll: true })
  }, [open])
  return (
    <header
      id="top"
      onKeyDown={(e) => {
        if (e.key === "Escape" && open) {
          setOpen(false)
          menu.current?.focus()
        }
      }}
    >
      <div className="wrap header-inner">
        <a className="brand" href="#top" onClick={() => setOpen(false)}>
          <img src={assetUrl("logo.svg?v=6a")} alt="" width="34" height="34" />
          Chimera
        </a>
        <nav
          id="sections"
          ref={sections}
          aria-label={t("Разделы", "Navigation")}
          data-open={open}
        >
          {nav.map(([id, label]) => (
            <a key={id} href={`#${id}`} onClick={() => setOpen(false)}>
              {label}
            </a>
          ))}
        </nav>
        <div className="links">
          <a href={assetUrl(en ? "./" : "en/")} lang={en ? "ru" : "en"}>
            <Languages size={17} />
            {en ? "RU" : "EN"}
          </a>
          <a href={repo}>
            GitHub <ArrowUpRight size={16} />
          </a>
          <Button
            size="icon"
            variant="outline"
            aria-expanded={open}
            ref={menu}
            aria-label={t("Меню", "Menu")}
            aria-controls="sections"
            className="menu"
            onClick={() => setOpen(!open)}
          >
            {open ? <X /> : <Menu />}
          </Button>
        </div>
      </div>
    </header>
  )
}

function Hero({ release }: { release: Release | null }) {
  const archive = platform && download(release, platform.suffix)
  return (
    <>
      <section className="hero">
        <div>
          <a className="eyebrow" href="#news">
            <span className="indicator" />
            Chimera {releaseVersion(release)} · MIT <ArrowUpRight size={15} />
          </a>
          <h1>
            {t("Обход блокировок", "Access blocked sites")}{" "}
            <span>{t("в одном окне", "from one app")}</span>
          </h1>
          <p>
            {t(
              "Chimera проверяет сайты в вашей сети и подбирает настройки для каждого сервиса. Стратегии, прокси, Telegram, hosts и DNS можно настроить вручную.",
              "Chimera tests sites on your network and finds settings for each service. You can also set up strategies, proxy, Telegram, hosts and DNS by hand."
            )}
          </p>
          <div className="actions">
            <Button
              size="lg"
              nativeButton={false}
              render={<a href={archive?.browser_download_url ?? "#download"} />}
            >
              <Download />
              {archive && platform
                ? t("Скачать для ", "Download for ") + platform.title
                : t("Скачать Chimera", "Download Chimera")}
            </Button>
            <a className="text-link" href="#features">
              {t("Открыть демо", "Try the demo")} <ArrowDown size={16} />
            </a>
          </div>
          <small>Windows · Linux · macOS</small>
        </div>
        <Guardian logo={assetUrl("logo.svg?v=6a")} />
      </section>
      <aside className="development">
        <Code2 aria-hidden="true" />
        <p>
          <strong>{t("Chimera на Rust", "Chimera in Rust")}</strong>{" "}
          {t(
            "На компьютере откройте окно Tauri, на телефоне — ту же панель по QR-коду.",
            "Open the Tauri window on your computer. Scan the QR code to use the same panel on your phone."
          )}
        </p>
        <a href={rustDocs}>
          {t("Как подключиться", "How to connect")} <ArrowUpRight size={16} />
        </a>
      </aside>
    </>
  )
}

function Features() {
  return (
    <section id="features">
      <Preview logo={assetUrl("logo.svg?v=6a")} />
      <div className="tools grid gap-8 sm:grid-cols-2 lg:grid-cols-3">
        {tools.map(({ icon: Icon, title, text }) => (
          <article key={title}>
            <h3>
              <Icon size={20} />
              {title}
            </h3>
            <p>{text}</p>
          </article>
        ))}
      </div>
    </section>
  )
}

function Downloads({ release }: { release: Release | null }) {
  return (
    <section id="download">
      <div className="section-heading">
        <h2>{t("Скачать Chimera", "Download Chimera")}</h2>
        <a className="text-link" href={releases}>
          {t("Все файлы на GitHub", "All files on GitHub")}{" "}
          <ArrowUpRight size={16} />
        </a>
      </div>
      <p className="caption">
        {t(
          "Во всех сборках есть окно, трей и команды для терминала.",
          "Every build includes a desktop window, tray icon and command line."
        )}
      </p>
      <div className="grid gap-4 md:grid-cols-3">
        {editions.map(({ id, title, text, suffix }) => {
          const archive = download(release, suffix)
          return (
            <article className="edition" key={id}>
              <h3>{title}</h3>
              <p>{text}</p>
              <small>
                {archive
                  ? `${release?.tag_name} · ${Math.ceil(archive.size / 1048576)} ${t("МБ", "MB")}`
                  : suffix}
              </small>
              <Button
                size="lg"
                variant={id === platform?.id ? "default" : "outline"}
                nativeButton={false}
                render={<a href={archive?.browser_download_url ?? releases} />}
              >
                {archive ? (
                  <>
                    <Download />
                    {t("Скачать", "Download")} {title}
                  </>
                ) : (
                  <>
                    {t("К релизу", "View release")}
                    <ArrowUpRight />
                  </>
                )}
              </Button>
            </article>
          )
        })}
      </div>
      <a className="text-link mt-6" href={rustDocs}>
        {t("Сборка из исходников", "Build from source")}{" "}
        <ArrowUpRight size={16} />
      </a>
    </section>
  )
}

function Agents() {
  const [status, setStatus] = useState<"idle" | "copied" | "failed">("idle")
  const prompt = t(
    "Настрой Chimera для моей сети. Прочитай AGENTS.md и skills/chimera/SKILL.md рядом с программой, сверь версии через chimera agent-info --json и проведи диагностику. Покажи план настройки. После моего подтверждения примени изменения и проверь результат.",
    "Configure Chimera for my network. Read AGENTS.md and skills/chimera/SKILL.md beside the app, check versions with chimera agent-info --json and run diagnostics. Show me your configuration plan. After my confirmation, apply the changes and verify the result."
  )
  async function copy() {
    try {
      await navigator.clipboard.writeText(prompt)
      setStatus("copied")
    } catch {
      setStatus("failed")
    }
  }
  return (
    <section id="agents" className="grid gap-8 md:grid-cols-2 md:gap-16">
      <div>
        <h2>{t("Настройка с агентом", "Setup with an agent")}</h2>
        <p className="caption">
          {t(
            "Если у вашего агента есть доступ к папке Chimera, отправьте ему этот запрос. Он сможет проверить сеть и предложить план изменений.",
            "If your agent can access the Chimera folder, send it this prompt to check your network and propose a plan."
          )}
        </p>
        <a
          className="text-link"
          href={`${repo}/blob/main/skills/chimera/SKILL.md`}
        >
          {t("Инструкции для агента", "Agent instructions")}
          <ArrowUpRight size={16} />
        </a>
      </div>
      <div className="prompt">
        <p>{prompt}</p>
        <Button variant="outline" onClick={copy}>
          {status === "copied" ? <Check /> : <Clipboard />}
          {status === "copied"
            ? t("Скопировано", "Copied")
            : t("Скопировать запрос", "Copy prompt")}
        </Button>
        {status === "failed" && (
          <p role="status">
            {t(
              "Выделите текст запроса и скопируйте вручную.",
              "Select the prompt text and copy it manually."
            )}
          </p>
        )}
      </div>
      <div className="commands md:col-span-2">
        <h3>
          <Terminal />
          {t("Проверка из терминала", "Terminal diagnostics")}
        </h3>
        <pre>
          <code>
            {
              "chimera agent-info --json\nchimera doctor --json\nchimera lists validate"
            }
          </code>
        </pre>
        <a
          className="text-link"
          href={`${repo}/blob/main/docs/${en ? "en/" : ""}CLI.md`}
        >
          {t("Справка CLI", "CLI reference")} <ArrowUpRight size={16} />
        </a>
      </div>
    </section>
  )
}

function News({ release }: { release: Release | null }) {
  const version = releaseVersion(release)
  const notes = releaseNotes(version, release?.body ?? "", en ? "en" : "ru")
  return (
    <section id="news">
      <div className="section-heading">
        <h2>{t("Что нового", "What’s new")}</h2>
        <a className="text-link" href={`${repo}/releases`}>
          {t("История релизов", "Release history")} <ArrowUpRight size={16} />
        </a>
      </div>
      <Collapsible className="row">
        <CollapsibleTrigger>
          Chimera {version} <ChevronDown />
        </CollapsibleTrigger>
        <CollapsibleContent>
          {notes && (
            <Suspense
              fallback={
                <p role="status">
                  {t("Загружаем заметки…", "Loading release notes…")}
                </p>
              }
            >
              <ReleaseNotes>{notes}</ReleaseNotes>
            </Suspense>
          )}
          <a
            className="text-link mt-4"
            href={release?.html_url ?? `${repo}/releases/tag/${version}`}
          >
            {t("Страница релиза", "Release page")}
            <ArrowRight size={16} />
          </a>
        </CollapsibleContent>
      </Collapsible>
    </section>
  )
}

export default function Landing() {
  const release = useRelease()
  useEffect(() => {
    const id = window.location.hash.slice(1)
    if (id) document.getElementById(id)?.scrollIntoView({ behavior: "instant" })
  }, [])
  return (
    <>
      <Header />
      <main className="wrap">
        <Hero release={release} />
        <Features />
        <Downloads release={release} />
        <Agents />
        <News release={release} />
        <section id="faq">
          <h2>{t("Частые вопросы", "Frequently asked questions")}</h2>
          {faqs.map(([question, answer]) => (
            <Collapsible key={question} className="row">
              <CollapsibleTrigger>
                {question} <ChevronDown />
              </CollapsibleTrigger>
              <CollapsibleContent>
                <p>{answer}</p>
              </CollapsibleContent>
            </Collapsible>
          ))}
        </section>
      </main>
      <footer>
        <div className="wrap">
          <span>Chimera · MIT</span>
          <a href={`${repo}/discussions`}>{t("Обсуждения", "Discussions")}</a>
          <a href={`${repo}/issues`}>
            {t("Сообщить о проблеме", "Report an issue")}
          </a>
          <a href={repo}>
            {t("Исходный код", "Source code")} <ArrowUpRight size={16} />
          </a>
        </div>
      </footer>
    </>
  )
}
