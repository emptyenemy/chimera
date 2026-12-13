import { useEffect, useState } from "react"
import {
  Check,
  CircleCheck,
  CircleDashed,
  CirclePause,
  List,
  LoaderCircle,
  MessagesSquare,
  Music2,
  Play,
  RotateCcw,
  Shield,
  SlidersHorizontal,
  Video,
  WandSparkles,
} from "lucide-react"
import "./preview.css"

const en = document.documentElement.lang === "en"
const t = (ru: string, english: string) => (en ? english : ru)

const pages = [
  { id: "auto", label: t("Автонастройка", "Auto setup"), icon: WandSparkles },
  { id: "strategy", label: t("Стратегии", "Strategies"), icon: Shield },
  { id: "lists", label: t("Списки", "Lists"), icon: List },
] as const
const groups = [
  {
    name: t("Видео", "Video"),
    icon: Video,
    domains: ["video.example", "stream.video.example", "img.video.example"],
  },
  {
    name: t("Общение", "Chat"),
    icon: MessagesSquare,
    domains: ["chat.example", "voice.chat.example"],
  },
  {
    name: t("Музыка", "Music"),
    icon: Music2,
    domains: ["music.example", "audio.music.example", "media.music.example"],
  },
]
const presets = ["GENERAL", "ALT", "ALT2", "ALT3", "ALT4", "ALT5"]
type Page = (typeof pages)[number]["id"]

// Only in-memory sample data. No access to the application, storage or network.
export function Preview({ logo }: { logo: string }) {
  const [page, setPage] = useState<Page>("auto")
  const [selected, setSelected] = useState([true, true, true])
  const [step, setStep] = useState(0)
  const [preset, setPreset] = useState(presets[0])
  const [enabled, setEnabled] = useState(false)
  const [list, setList] = useState(0)
  const [content, setContent] = useState(
    groups.map((g) => g.domains.join("\n"))
  )
  const active = selected.filter(Boolean).length
  const working = step > 0 && step <= active
  const done = step > active
  const title = pages.find((p) => p.id === page)!.label
  useEffect(() => {
    if (!working) return
    const id = window.setTimeout(() => {
      if (step === active) {
        setEnabled(true)
        setPreset(presets[1])
      }
      setStep(step + 1)
    }, 650)
    return () => window.clearTimeout(id)
  }, [step, active, working])

  function reset() {
    setSelected(groups.map(() => true))
    setStep(0)
    setPreset(presets[0])
    setEnabled(false)
    setList(0)
    setContent(groups.map((g) => g.domains.join("\n")))
    setPage("auto")
  }
  function count(i: number) {
    return content[i].split("\n").filter((line) => line.trim()).length
  }
  const scope = t("Демо", "Demo")
  return (
    <>
      <h2>{t("Попробуйте Chimera", "Try Chimera")}</h2>
      <p className="caption">
        {t(
          "В демо всё работает на примерах. Настройки вашего устройства не изменятся.",
          "Explore the controls with sample data. Your device settings stay unchanged."
        )}
      </p>
      <div className="demo" data-demo={page}>
        <div className="demo-bar">
          <img src={logo} width="27" height="27" alt="" />
          <b>Chimera</b>
          <span>{scope}</span>
          <button
            type="button"
            onClick={reset}
            title={t("Сбросить демо", "Reset demo")}
          >
            <RotateCcw size={15} />
            {t("Сначала", "Reset")}
          </button>
        </div>
        <div
          className="demo-nav"
          role="group"
          aria-label={t("Разделы макета", "Demo pages")}
        >
          {pages.map(({ id, icon: Icon, label }) => (
            <button
              type="button"
              key={id}
              aria-pressed={page === id}
              onClick={() => setPage(id)}
            >
              <Icon size={18} />
              {label}
            </button>
          ))}
          <div className="demo-indicator">
            <i data-active={enabled} />
            {enabled
              ? t("Стратегия включена", "Strategy active")
              : t("Модули выключены", "Modules off")}
          </div>
        </div>
        <div className="demo-main">
          <h3>{title}</h3>
          {page === "auto" && (
            <>
              <p>
                {t(
                  "Выберите сервисы, для которых нужно подобрать подключение.",
                  "Choose which services to set up."
                )}
              </p>
              <div className="demo-table">
                {groups.map(({ name, icon: Icon }, i) => {
                  const order = selected.slice(0, i + 1).filter(Boolean).length
                  const complete = selected[i] && step > order
                  const pending = selected[i] && step === order
                  return (
                    <label key={name}>
                      <input
                        type="checkbox"
                        checked={selected[i]}
                        disabled={working || done}
                        onChange={() =>
                          setSelected(
                            selected.map((v, j) => (j === i ? !v : v))
                          )
                        }
                      />
                      <span className="demo-icon">
                        <Icon size={18} />
                      </span>
                      <span className="demo-details">
                        <b>{name}</b>
                        <small>
                          {content[i].split("\n").find((l) => l.trim()) ||
                            t("Список пуст", "Empty list")}
                        </small>
                      </span>
                      <span className="demo-state" data-ready={complete}>
                        {complete ? (
                          <>
                            <CircleCheck size={16} />
                            {t("Доступно", "Available")}
                          </>
                        ) : pending ? (
                          <>
                            <LoaderCircle size={16} className="animate-spin" />
                            {t("Проверка", "Checking")}
                          </>
                        ) : (
                          <>
                            <CircleDashed size={16} />
                            {selected[i]
                              ? t("Ожидает", "Waiting")
                              : t("Пропуск", "Skipped")}
                          </>
                        )}
                      </span>
                    </label>
                  )
                })}
              </div>
              <div className="demo-actions" aria-live="polite">
                {done ? (
                  <>
                    <button
                      className="demo-primary"
                      onClick={() => setPage("strategy")}
                    >
                      <SlidersHorizontal size={16} />
                      {t("Стратегия", "Strategy")} {preset}
                    </button>
                    <button
                      onClick={() => {
                        setStep(0)
                        setEnabled(false)
                        setPreset(presets[0])
                      }}
                    >
                      {t("Отменить настройку", "Undo setup")}
                    </button>
                  </>
                ) : (
                  <>
                    <button
                      className="demo-primary"
                      disabled={!active}
                      onClick={() => setStep(working ? 0 : 1)}
                    >
                      {working ? (
                        <CirclePause size={17} />
                      ) : (
                        <WandSparkles size={17} />
                      )}
                      {working
                        ? t("Остановить", "Stop")
                        : t("Настроить", "Set up")}
                    </button>
                    <span>
                      {working
                        ? t("Проверяем", "Checking") +
                          " " +
                          step +
                          " / " +
                          active
                        : t("Выбрано", "Selected") +
                          " " +
                          active +
                          " / " +
                          groups.length}
                    </span>
                  </>
                )}
              </div>
            </>
          )}
          {page === "strategy" && (
            <>
              <p>
                {t(
                  "Выберите стратегию для отмеченных сервисов. Можно менять её на ходу.",
                  "Choose a strategy for the selected services. Switch at any time."
                )}
              </p>
              <div className="demo-presets">
                {presets.map((id) => (
                  <button
                    key={id}
                    disabled={working}
                    aria-pressed={preset === id}
                    onClick={() => setPreset(id)}
                  >
                    {id}
                    {id === preset && <Check size={17} />}
                  </button>
                ))}
              </div>
              <div className="demo-summary">
                <Shield size={22} />
                <div className="demo-details">
                  <b>{preset}</b>
                  <small>
                    {groups
                      .filter((_, i) => selected[i])
                      .map((g) => g.name)
                      .join(" · ") || t("Нет сервисов", "No services")}
                  </small>
                </div>
                <button onClick={() => setPage("lists")}>
                  <List size={16} />
                  {pages[2].label}
                </button>
              </div>
              <div className="demo-actions" aria-live="polite">
                <button
                  className="demo-primary"
                  disabled={working || !active}
                  onClick={() => {
                    setStep(0)
                    setEnabled(!enabled)
                  }}
                >
                  {enabled ? <CirclePause size={16} /> : <Play size={16} />}
                  {enabled
                    ? t("Выключить", "Turn off")
                    : t("Включить", "Turn on")}
                </button>
                <span>
                  {working
                    ? t("Идёт автонастройка", "Setup in progress")
                    : enabled
                      ? t("Работает", "Running")
                      : t("Остановлено", "Stopped")}
                </span>
              </div>
            </>
          )}
          {page === "lists" && (
            <>
              <p>
                {t(
                  "Попробуйте добавить домен. Каждый адрес начинается с новой строки.",
                  "Try adding a domain. Use one address per line."
                )}
              </p>
              <div className="demo-groups">
                {groups.map(({ name }, i) => (
                  <button
                    key={name}
                    aria-pressed={list === i}
                    onClick={() => setList(i)}
                  >
                    {name} <span>{count(i)}</span>
                  </button>
                ))}
              </div>
              <textarea
                aria-label={t("Домены", "Domains")}
                maxLength={1024}
                spellCheck={false}
                autoComplete="off"
                value={content[list]}
                onChange={(event) =>
                  setContent(
                    content.map((s, i) => (i === list ? event.target.value : s))
                  )
                }
              />
              <div className="demo-actions">
                <button
                  className="demo-primary"
                  onClick={() => setPage("auto")}
                >
                  <WandSparkles size={16} />
                  {pages[0].label}
                </button>
                <span>{t("Только в этой вкладке", "Only in this tab")}</span>
              </div>
            </>
          )}
        </div>
      </div>
    </>
  )
}
