<p align="center"><img src="assets/logo/social-preview-en.png" alt="Chimera · Guardian of the network" width="100%"></p>

<p align="center"><a href="README.md">Русский</a> · <b>English</b></p>

<p align="center">
  <a href="https://github.com/emptyenemy/chimera/releases/latest"><b>Download</b></a> ·
  <a href="https://emptyenemy.github.io/chimera/en/">Website</a> ·
  <a href="docs/RUST.md">Rust and Tauri</a> ·
  <a href="docs/ROADMAP.md">Roadmap</a> ·
  <a href="https://github.com/emptyenemy/chimera/issues/new">Report a problem</a>
</p>

**Chimera** brings tools for accessing blocked services in Russia into one application for Windows, Linux and macOS. Strategies, proxies, Telegram proxy, hosts overrides and DNS share domain lists. The source code is available under the MIT license.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screens/autotune-en-dark.png">
    <img src="assets/screens/autotune-en-light.png" alt="Auto-setup: Chimera picked a strategy for YouTube and hosts for ChatGPT on its own" width="100%">
  </picture>
</p>

## Quick start

Get the [latest release](https://github.com/emptyenemy/chimera/releases/latest). On Windows x64 extract the ZIP and open `Chimera.exe` with WebView2. On Linux x64 mark the AppImage as executable. On macOS 14+ with Apple Silicon use the archive ending in `arm64.app.zip`. The app uses an ad hoc signature without Apple notarization. macOS may block it.

Search for a service in Lists and add it to zapret. Auto-setup can check availability before making changes. System changes require administrator privileges. To control modules from your phone, enable local network access in Settings → General and scan the QR code. Use only a trusted network because HTTP traffic is unencrypted.

[Installation and builds](docs/RUST.md) · [Changes in 2.0](release-notes/2.0.0.en.md)

## Features

The tools work independently and share domain lists:

- **Strategies (zapret2 or zapret1)**: DPI bypass through either [bol-van/zapret2](https://github.com/bol-van/zapret2) (winws2) or the first [bol-van/zapret](https://github.com/bol-van/zapret) (winws). The [Flowseal/zapret-discord-youtube](https://github.com/Flowseal/zapret-discord-youtube) strategies are built in: on zapret1 they run as they are, on zapret2 as an exact translation. Your own strategies live in an editor: from scratch, as a copy of a built-in one or imported from someone's winws1 `.bat`, translated on the fly for zapret2 and checked by the engine itself before starting. Fresh strategies and site lists arrive over the air, without a new program version.
- **Proxy (sing-box)**: every protocol of the core, from VLESS, VMess, Trojan and Shadowsocks to Hysteria2, TUIC and WireGuard, for selected domains. A provider subscription works too: Chimera downloads its servers and picks the fastest. Sites behind Cloudflare go through the proxy all at once, with one list; when the provider is in Russia, Russian banks and government portals bypass the proxy even in full TUN. PAC mode works without administrator rights; TUN supports routing by application or all traffic.
- **Telegram proxy**: local MTProto proxy powered by [Flowseal/tg-ws-proxy](https://github.com/Flowseal/tg-ws-proxy).
- **Hosts**: override system hosts entries using alternative DNS providers such as xbox, comss and malw, or ready-made hosts files by link: the built-in one from Flowseal and your own. Freshness is checked against the link; updates are one click or automatic.
- **Always direct**: Russian services (about 1800 domains from [v2fly](https://github.com/v2fly/domain-list-community)) and, optionally, the whole .ru/.su/.рф zones are left alone by the proxy, the strategies and hosts.
- **DNS**: select system DNS, measure server response times and try changes with automatic rollback.
- **Checks**: RKN registry checks through [cheburcheck](https://github.com/LowderPlay/cheburcheck), plus domain reachability from your computer.
- **Auto-setup**: one button. Chimera checks services from your computer, tries strategies, hosts providers, DNS and the proxy on its own, and keeps what makes the sites open. Fast and smart modes, Fix for a single service, one-click undo, and the working option is remembered per network ([details](docs/AUTOTUNE.md)).
- **Agent setup**: bundled skill, instructions, versioned docs and JSON commands let your agent diagnose and configure Chimera at your request.
- **Share configurations**: export selected sections to a `.chimera` file; preview the contents before importing.
- **Import backups**: preview and restore through the window or CLI; save the current state before restoring and roll back on failure ([details, in Russian](docs/BACKUPS.md)).
- **CLI and TUI**: commands and a keyboard menu with arrows/WASD for controlling the application or service.
- **Configuration trials**: strategies, hosts on/off and TUN with control checks, confirmation and automatic rollback ([details, in Russian](docs/TRIALS.md)).
- **Verified configuration**: checks of the sites you choose, a pinned snapshot and “Restore what worked” in the window, CLI and TUI.
- **Route explanation**: `chimera explain <domain or IP>` and Ctrl+E in the TUI show the matching lists, why the proxy was chosen and the hosts entries ([details, in Russian](docs/ROUTES.md)).
- **Live lists**: edits to `lists/*.txt` are validated and applied automatically.
- **Languages and themes**: Russian/English and system/light/dark themes, selectable in Settings.

## Architecture and builds

The [Rust code](src/) implements the core, terminal, networking modules and Tauri shell. The shared [web interface](frontend/) uses React and TypeScript. The Telegram proxy is built in. Zapret and [sing-box](https://github.com/SagerNet/sing-box) download separately. macOS uses [ZapretMac](https://github.com/Flowseal/zapret-mac-discord-youtube) profiles.

Install rustup, the Node.js version from `frontend/.node-version` and the [platform dependencies](.github/workflows/rust.yml). Packaged builds run without Python, Git or Node.js.

```sh
npm ci --prefix frontend
npm --prefix frontend run build
cargo test --locked --all-targets
cargo run --locked --release --example package
```

`chimera --help` · `chimera docs` · `chimera agent-info --json` · [AGENTS.md](AGENTS.md) · [CLI](docs/CLI.md) · [MIT](LICENSE)

Previous version · [Chimera 1.x](https://github.com/emptyenemy/chimera/blob/v1.0.5/README.en.md)
