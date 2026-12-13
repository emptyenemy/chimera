<p align="center">
  <img src="assets/logo/social-preview.png" alt="Chimera · Хранительница сети" width="100%">
</p>

<p align="center">
  <a href="https://github.com/emptyenemy/chimera/releases/latest"><img alt="Релиз" src="https://img.shields.io/github/v/release/emptyenemy/chimera?style=flat-square&labelColor=0a0a0a&color=525252"></a>
  <a href="LICENSE"><img alt="Лицензия" src="https://img.shields.io/github/license/emptyenemy/chimera?style=flat-square&labelColor=0a0a0a&color=525252"></a>
  <img alt="Платформа" src="https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-525252?style=flat-square&labelColor=0a0a0a">
  <a href="https://github.com/emptyenemy/chimera/actions/workflows/rust.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/emptyenemy/chimera/rust.yml?branch=main&style=flat-square&labelColor=0a0a0a&label=CI"></a>
</p>

<p align="center">
  <a href="https://github.com/emptyenemy/chimera/releases/latest"><b>Скачать</b></a>
  &nbsp;·&nbsp;
  <a href="https://emptyenemy.github.io/chimera/">Сайт</a>
  &nbsp;·&nbsp;
  <a href="docs/RUST.md">Версия на Rust</a>
  &nbsp;·&nbsp;
  <a href="docs/ROADMAP.md">Планы</a>
  &nbsp;·&nbsp;
  <a href="https://github.com/emptyenemy/chimera/issues/new">Сообщить о проблеме</a>
</p>

<p align="center"><b>Русский</b> · <a href="README.en.md">English</a></p>

---

**Chimera** — одно окно вместо набора скриптов для обхода блокировок в России (ТСПУ Роскомнадзора). Стратегии, прокси, Telegram, hosts и DNS собраны в одном приложении для Windows, Linux и macOS, а общий список сайтов работает сразу во всех способах. Исходный код открыт, лицензия MIT.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screens/autotune-ru-dark.png">
    <img src="assets/screens/autotune-ru-light.png" alt="Автонастройка: Chimera сама подобрала стратегию для YouTube и hosts для ChatGPT" width="100%">
  </picture>
</p>

## Быстрый старт

Скачайте [последний выпуск](https://github.com/emptyenemy/chimera/releases/latest). В Windows x64 распакуйте ZIP и запустите `Chimera.exe` с WebView2. В Linux x64 разрешите запуск AppImage. Для macOS 14+ на Apple Silicon выберите `arm64.app.zip`. У сборки macOS локальная подпись без заверения Apple. Система может заблокировать запуск.

Откройте «Списки», найдите сервис и подключите его к zapret. В «Автонастройке» можно проверить доступность без изменения системы. Для подбора настроек нужны права администратора. Чтобы управлять модулями с телефона, в «Настройки → Общее» включите доступ по локальной сети и сканируйте QR-код. Используйте только доверенную сеть. Трафик HTTP не шифруется.

[Установка, перенос профиля и сборка](docs/RUST.md) · [Что изменилось в 2.0](release-notes/2.0.0.ru.md)

## Возможности

Способы независимы друг от друга и работают поверх общего слоя списков доменов:

- **Автонастройка** — одна кнопка: Chimera проверяет сервисы с вашего компьютера, пробует DNS, hosts, zapret и прокси по очереди и оставляет то, при чём сайты открываются. Быстрый и умный режим, «Починить» у отдельного сервиса, откат одним действием, рабочий вариант запоминается для сети ([подробности](docs/AUTOTUNE.md));
- **Настройка через агента** — скилл, инструкция, диагностика и CLI с JSON: агент может настроить Chimera по вашей просьбе;
- **Обмен конфигом** — экспорт выбранных разделов в `.chimera`, просмотр до импорта. Ссылка прокси и секрет Telegram не экспортируются;
- **Бэкапы настроек** — полные и автоматические снимки, сравнение, предпросмотр восстановления и откат при ошибке ([подробности](docs/BACKUPS.md));
- **Проверенная конфигурация** — проверка выбранных сайтов, закреплённый снимок и «Вернуть как работало» в окне, CLI и TUI;
- **Списки на лету** — правки через окно, CLI или `lists/*.txt` автоматически подхватываются работающей программой;
- **Разбор маршрута** — `chimera explain <домен или IP>` и Ctrl+E
  в TUI показывают совпавшие списки, причину выбора прокси и записи hosts ([подробности](docs/ROUTES.md));
- **CLI и TUI** — команды и клавиатурное меню со стрелками/WASD, работа с приложением или службой;
  редактор списков прямо в терминале: E, Ctrl+S, черновики при ошибках;
- **Пробы настроек** — стратегии, включение/выключение hosts и TUN с проверками, подтверждением и автооткатом ([подробности](docs/TRIALS.md));

- **Стратегии (zapret2 или zapret1)** — обход DPI на выбор через [bol-van/zapret2](https://github.com/bol-van/zapret2) (winws2) или первый [bol-van/zapret](https://github.com/bol-van/zapret) (winws). Стратегии [Flowseal/zapret-discord-youtube](https://github.com/Flowseal/zapret-discord-youtube) встроены: на zapret1 они идут как есть, на zapret2 — в точном переводе. Свои стратегии — в редакторе: с нуля, копией встроенной или импортом чужого `.bat` под winws1, который на zapret2 переводится на лету, с проверкой самим движком до запуска. Свежие стратегии и списки сайтов приходят по воздуху, без новой версии программы;
- **Прокси (sing-box)** — любой протокол ядра: VLESS, VMess, Trojan, Shadowsocks, Hysteria2, TUIC, AnyTLS, NaiveProxy, WireGuard, SSH, SOCKS, HTTP(S) и JSON outbound; формат ссылки определяется сам. Подписка провайдера — тоже: Chimera скачает её серверы и выберет самый быстрый. Сайты за Cloudflare пускаются через прокси разом, одним списком; российские банки и госуслуги, если провайдер в России, идут мимо прокси даже в полном TUN. Выборочно только для доменов из списков (режим PAC без админа или TUN);
- **Telegram-прокси** — MTProto-прокси на базе [Flowseal/tg-ws-proxy](https://github.com/Flowseal/tg-ws-proxy);
- **Hosts** — подмена IP в системном hosts через «разблокирующие» DNS (xbox / comss / malw) или готовые файлы hosts по ссылке: встроенный от Flowseal и свои. Актуальность проверяется по ссылке, обновление — кнопкой или автоматически;
- **Всегда напрямую** — российские сервисы (около 1800 доменов из [v2fly](https://github.com/v2fly/domain-list-community)) и, по желанию, все зоны .ru/.su/.рф не трогает ни прокси, ни стратегии, ни hosts;
- **DNS** — переключение системного DNS (DNS Jumper внутри программы);
- **Проверки** — блокировка по реестру РКН ([cheburcheck](https://github.com/LowderPlay/cheburcheck)) и локальная достижимость доменов.

## Устройство и сборка

В [src](src/) находятся ядро на Rust, команды, режим терминала, сетевые модули и управление окном Tauri. [Веб-интерфейс](frontend/) написан на React и TypeScript. Telegram-прокси встроен в ядро. Zapret и [sing-box](https://github.com/SagerNet/sing-box) загружаются отдельно. Для macOS используются профили [ZapretMac](https://github.com/Flowseal/zapret-mac-discord-youtube).

Для сборки нужны rustup, Node.js из `frontend/.node-version` и [системные зависимости](.github/workflows/rust.yml). В готовых сборках Python, Git и Node.js не требуются.

```sh
npm ci --prefix frontend
npm --prefix frontend run build
cargo test --locked --all-targets
cargo run --locked --release --example package
```

`chimera --help` · `chimera docs` · `chimera agent-info --json` · [AGENTS.md](AGENTS.md) · [CLI](docs/CLI.md) · [MIT](LICENSE)

Материалы для прежней версии · [Chimera 1.x](https://github.com/emptyenemy/chimera/blob/v1.0.5/README.md)
