//! Keyboard menus derived from the latest complete state snapshot.
use super::{state::App, *};
use std::collections::BTreeSet;

pub(super) const SECTIONS: [&str; 9] = [
    "overview",
    "strategies",
    "lists",
    "proxy",
    "hosts",
    "dns",
    "tg",
    "logs",
    "settings",
];
pub(super) const LOGS: [&str; 3] = ["winws", "proxy", "tg"];
pub(super) type Rows = Vec<(String, Action)>;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Prompt {
    Search,
    Service,
    Verify,
    App,
    Route,
}

#[derive(Clone)]
pub(super) enum Action {
    Open(&'static str),
    Run(Vec<String>),
    Prompt(Prompt),
    Confirm(String, Box<Action>),
    Pick(String, Rows),
    Adapter(String),
    Assign(String, BTreeSet<String>),
    List(String),
    Edit(String),
    Reload,
    Quit,
    Preview(String),
    Add(String),
    Remove(String),
    ToggleList(String, String),
}

fn run(parts: &[&str]) -> Action {
    Action::Run(args(parts))
}
pub(super) fn confirm(text: String, action: Action) -> Action {
    Action::Confirm(text, Box::new(action))
}

impl App<'_> {
    pub fn title(&self, section: &str) -> String {
        match section {
            "hosts" => "Hosts".into(),
            "dns" => "DNS".into(),
            "tg" => "Telegram".into(),
            "home" => self.t("menu.title"),
            "fix" => self.t("autotune.title"),
            _ => self.t(&format!("textual_app.{section}")),
        }
    }

    pub fn prompt_title(&self, p: Prompt) -> String {
        self.t(match p {
            Prompt::Service => {
                return if self.ctx.lang == "en" {
                    "Find service · name or domain"
                } else {
                    "Найти сервис · название или домен"
                }
                .into();
            }
            Prompt::App => "classic.add_app",
            Prompt::Search => "panes.search_strategies",
            Prompt::Route => "route.prompt",
            Prompt::Verify => "classic.verify_domains",
        })
    }

    pub fn list_options(&self, name: &str) -> Rows {
        let mut rows = vec![(self.t("classic.edit_file"), Action::Edit(name.into()))];
        for (group, title) in [("winws", "DPI".into()), ("proxy", self.title("proxy"))] {
            let enabled = items(&self.data["status"][group]["lists"])
                .iter()
                .any(|v| v == name);
            rows.push((
                format!("{} {title}", if enabled { "[+]" } else { "[-]" }),
                Action::ToggleList(group.into(), name.into()),
            ));
        }
        rows.push((self.t("classic.hosts_assignments"), Action::Open("hosts")));
        rows.push((
            self.ctx.tr("cli.cmd.lists.validate.summary"),
            run(&["lists", "validate", name]),
        ));
        rows
    }

    pub fn rows(&self) -> (String, Rows) {
        use Action::*;
        let t = |key: &str| self.t(key);
        let mut rows = Rows::new();
        let data = &self.data;
        let status = &data["status"];
        let state = &status[self.section];
        let flag = |active| {
            t(if active {
                "classic.enabled"
            } else {
                "classic.disabled"
            })
        };
        let toggle = |group: &str| {
            let st = &status[group];
            if group == "hosts" {
                run(&["hosts", if st["enabled"] == true { "off" } else { "on" }])
            } else if st["running"] == true {
                run(&[group, "stop"])
            } else if group == "winws" && string(&st["last_strategy"]).is_empty() {
                Open("strategies")
            } else {
                run(&[group, "start"])
            }
        };
        let row = |group: &str| {
            let active = status[group]["running"] == true;
            (
                t(if active { "panes.stop" } else { "panes.start" }),
                toggle(group),
            )
        };
        let summary = match self.section {
            "home" => {
                let mut active = Vec::new();
                for (i, key) in SECTIONS.iter().enumerate() {
                    let group = if i == 1 { "winws" } else { *key };
                    let mut line = self.title(key);
                    if status[group]["running"] == true || status[group]["applied"] == true {
                        active.push(line.clone());
                        line.push_str("  ●");
                    }
                    rows.push((line, Open(key)));
                }
                if active.is_empty() {
                    t("menu.idle")
                } else {
                    t("menu.active").replace("{modules}", &active.join(" · "))
                }
            }
            "overview" => {
                for (group, title) in [
                    ("winws", "DPI".into()),
                    ("proxy", self.title("proxy")),
                    ("tg", "Telegram".into()),
                    ("hosts", "Hosts".into()),
                ] {
                    let st = &status[group];
                    let label = flag(
                        st[if group == "hosts" {
                            "enabled"
                        } else {
                            "running"
                        }] == true,
                    );
                    let detail = st["current"].as_str().unwrap_or(string(&st["mode"]));
                    rows.push((format!("{title}   {label}   {detail}"), toggle(group)));
                }
                rows.push((t("autotune.open"), Open("fix")));
                rows.push((
                    t("panes.turn_everything_off"),
                    confirm(
                        t("panes.turn_off_bypass_proxy_telegram_proxy_service_and"),
                        run(&["panic"]),
                    ),
                ));
                rows.push((t("route.title"), Action::Prompt(self::Prompt::Route)));
                t("classic.overview").replace("{version}", string(&status["app"]["version"]))
            }
            "strategies" => {
                if data["strategies"].is_null() {
                    return (t("editor.loading"), rows);
                }
                rows.push((
                    t("classic.search").replace("{query}", &self.search),
                    Action::Prompt(self::Prompt::Search),
                ));
                rows.push((t("panes.stop_bypass"), run(&["winws", "stop"])));
                let query = self.search.to_lowercase();
                for item in items(&data["strategies"]) {
                    let id = string(&item["id"]);
                    let description = item["desc"].as_str().unwrap_or(string(&item["name"]));
                    let name = format!("{id}  ·  {description}");
                    if !name.to_lowercase().contains(&query) {
                        continue;
                    }
                    let mark = if status["winws"]["current"] == id {
                        "[*]"
                    } else {
                        "[ ]"
                    };
                    rows.push((format!("{mark} {name}"), run(&["winws", "start", id])));
                }
                format!(
                    "{}  ·  {}",
                    flag(status["winws"]["running"] == true),
                    string(&status["winws"]["current"])
                )
            }
            "lists" => {
                for item in items(&data["lists"]) {
                    let name = string(&item["name"]);
                    let dirty = if self.drafts.get(name).is_some_and(|d| d.dirty()) {
                        " *"
                    } else {
                        ""
                    };
                    let mut msg = format!("{name}{dirty}   ·   {}", item["count"]);
                    for group in ["winws", "proxy"] {
                        if items(&status[group]["lists"]).iter().any(|s| s == name) {
                            msg.push_str(&format!("   {group}"))
                        }
                    }
                    if item["hosts"] == true {
                        msg.push_str("   Hosts");
                    }
                    rows.push((msg, List(name.into())));
                }
                t("classic.lists")
            }
            "proxy" => {
                rows.push(row("proxy"));
                let modes = [
                    ("pac", "pac_no_administrator_rights"),
                    ("split", "selective_tun_applications"),
                    ("tun", "tun_all_traffic"),
                ];
                rows.push((
                    t("classic.proxy_mode").replace("{mode}", string(&state["mode"])),
                    Pick(
                        t("classic.choose_proxy_mode"),
                        modes
                            .iter()
                            .map(|(mode, key)| {
                                (t(&format!("panes.{key}")), run(&["proxy", "mode", mode]))
                            })
                            .collect(),
                    ),
                ));
                rows.push((t("classic.add_app"), Action::Prompt(self::Prompt::App)));
                let apps = names(&state["apps"]);
                rows.push((
                    t("classic.apps").replace("{count}", &apps.len().to_string()),
                    Pick(
                        t("classic.remove_app"),
                        apps.into_iter().map(|s| (s.clone(), Remove(s))).collect(),
                    ),
                ));
                for name in &self.retry_apps {
                    rows.push((
                        t("classic.retry_app").replace("{name}", name),
                        Add(name.clone()),
                    ))
                }
                format!(
                    "sing-box   {}   {}",
                    string(&state["core"]["version"]),
                    flag(state["running"] == true)
                )
            }
            "hosts" => {
                rows.push((
                    format!("Hosts   {}", flag(state["enabled"] == true)),
                    toggle("hosts"),
                ));
                for p in items(&data["hosts"]["providers"]) {
                    let id = string(&p["id"]);
                    let name = p["name"].as_str().unwrap_or(id);
                    let value = &state["assignments"][id];
                    let assigned = names(value);
                    if p["type"] == "static" {
                        let enabled = value == true || !assigned.is_empty();
                        let entry = format!("{id}={}", if enabled { "" } else { "on" });
                        rows.push((
                            format!("{name}  {}", flag(enabled)),
                            run(&["hosts", "assign", &entry]),
                        ));
                    } else {
                        rows.push((
                            format!("{name}   {}", assigned.join(", ")),
                            Assign(id.into(), assigned.into_iter().collect()),
                        ));
                    }
                }
                let applied = t(if state["applied"] == true {
                    "classic.applied"
                } else {
                    "classic.not_applied"
                });
                format!(
                    "{}   ·   {applied}",
                    t("classic.hosts_state").replace("{count}", &state["count"].to_string())
                )
            }
            "dns" => {
                let dns = &data["dns"];
                let adapters = items(&dns["adapters"]);
                let adapter_id = self.adapter.parse::<u64>().ok();
                let selected = adapters
                    .iter()
                    .find(|a| a["index"].as_u64() == adapter_id)
                    .or(adapters.first())
                    .unwrap_or(&Value::Null);
                let idx = selected["index"].to_string();
                let choices = adapters
                    .iter()
                    .map(|a| {
                        (
                            string(&a["name"]).to_string(),
                            Adapter(a["index"].to_string()),
                        )
                    })
                    .collect();
                rows.push((
                    t("classic.adapter").replace("{name}", string(&selected["name"])),
                    Pick(t("panes.adapter"), choices),
                ));
                if !selected.is_null() {
                    let choices = items(&dns["providers"])
                        .iter()
                        .map(|p| {
                            let id = string(&p["id"]);
                            let title = format!(
                                "{}   ·   {}",
                                string(&p["name"]),
                                names(&p["servers"]).join(", ")
                            );
                            let warning = label(
                                self.ctx,
                                "panes.set_dns_on_adapter_if_not_confirmed_within_s_the",
                                &[("p0", id), ("p1", &idx), ("p2", "15")],
                            );
                            (
                                title,
                                confirm(
                                    warning,
                                    run(&["dns", "trial", &idx, id, "--seconds", "15"]),
                                ),
                            )
                        })
                        .collect();
                    rows.push((t("classic.set_dns"), Pick(t("panes.provider"), choices)));
                    rows.push((
                        t("panes.reset_to_dhcp"),
                        confirm(
                            t("panes.reset_dns_for_adapter_to_automatic_dhcp")
                                .replace("{p0}", &idx),
                            run(&["dns", "reset", &idx]),
                        ),
                    ));
                }
                let mut summary =
                    t("classic.dns_state").replace("{dns}", &names(&selected["dns"]).join(", "));
                if let Some(trial) = items(&dns["trials"]).first() {
                    summary = label(
                        self.ctx,
                        "panes.dns_trial_on_adapter_rollback_in_s_keep_or_resto",
                        &[
                            ("p0", &trial["adapter"].to_string()),
                            ("p1", string(&trial["provider"])),
                            ("p2", &trial["seconds_left"].to_string()),
                        ],
                    );
                    rows.push((t("panes.keep"), run(&["dns", "trial-confirm"])));
                    rows.push((t("panes.restore_now"), run(&["dns", "trial-revert"])));
                }
                summary
            }
            "tg" => {
                rows.push(row("tg"));
                let enabled = state["cfproxy_h2_media"] != false;
                rows.push((
                    t(if enabled { "tg.h2.off" } else { "tg.h2.on" }),
                    run(&["tg", "advanced", &format!("cfproxy_h2_media={}", !enabled)]),
                ));
                rows.push(("Telegram URL".into(), run(&["tg", "link"])));
                rows.push((
                    self.ctx.tr("cli.cmd.tg.stats.summary"),
                    run(&["tg", "stats"]),
                ));
                let mut summary = format!(
                    "{}   {}:{}",
                    flag(state["running"] == true),
                    string(&state["host"]),
                    state["port"]
                );
                if let Some(map) = data["stats"].as_object() {
                    for (k, v) in map.iter().filter(|(_, v)| v.is_number()).take(3) {
                        summary.push_str(&format!("   ·   {k} {v}"));
                    }
                }
                summary
            }
            "settings" => {
                for (key, choices, prefix) in [
                    ("theme", ["system", "light", "dark"], "panes"),
                    ("language", ["auto", "ru", "en"], "settings.language"),
                ] {
                    let field = if key == "language" { "lang" } else { "theme" };
                    let msg = t(&format!("classic.{key}"))
                        .replace("{value}", string(&data["config"][field]));
                    let options = choices
                        .iter()
                        .map(|x| {
                            (
                                t(&format!("{prefix}.{x}")),
                                run(&["config", "set", field, x]),
                            )
                        })
                        .collect();
                    rows.push((msg.clone(), Pick(msg, options)));
                }
                rows.push((t("verified.verify"), Action::Prompt(self::Prompt::Verify)));
                let backup = &data["verified"]["backup"];
                if let Some(id) = backup["id"].as_str() {
                    rows.push((t("verified.restore"), Preview(id.into())));
                    format!(
                        "{}   {}",
                        t("verified.title"),
                        string(&backup["checked_at"])
                    )
                } else {
                    self.ctx.tr("cli.verified.empty")
                }
            }
            "fix" => {
                let active = &data["fix"]["active"];
                let phase = string(&active["phase"]);
                if phase == "running" {
                    rows.push((t("autotune.cancel"), run(&["fix", "cancel"])));
                    t("autotune.running").replace(
                        "{progress}",
                        &console::render(&active["current"]).replace('\n', " · "),
                    )
                } else {
                    if phase == "done" {
                        rows.push((t("autotune.keep"), run(&["fix", "keep"])))
                    }
                    if matches!(phase, "done" | "interrupted" | "rollback_failed") {
                        rows.push((t("autotune.revert"), run(&["fix", "revert"])))
                    }
                    rows.push((t("autotune.fast"), run(&["fix", "run"])));
                    rows.push((t("autotune.smart"), run(&["fix", "run", "--smart"])));
                    rows.push((
                        t("autotune.fix_one"),
                        Pick(
                            t("autotune.choose_service"),
                            items(&data["services"])
                                .iter()
                                .map(|s| {
                                    let n = string(&s["name"]);
                                    (n.into(), run(&["fix", "run", n]))
                                })
                                .collect(),
                        ),
                    ));
                    rows.push((t("autotune.check"), run(&["fix", "check"])));
                    let en = self.ctx.lang == "en";
                    let test = if en {
                        "Compare strategies"
                    } else {
                        "Сравнить стратегии"
                    };
                    rows.push((test.into(),Pick(test.into(),items(&data["services"]).iter().map(|s|{
                        let n=string(&s["name"]);
                        let warning=if en {"Temporarily switch strategies and restore settings afterwards? Connections may drop."}else{"Временно переключать стратегии и вернуть исходные настройки после проверки? Возможны разрывы соединения."};
                        (n.into(),confirm(format!("{n} · {warning}"),run(&["fix","run",n,"--test-strategies"])))
                    }).collect())));
                    rows.push((
                        self.ctx.tr("cli.cmd.fix.status.summary"),
                        run(&["fix", "status"]),
                    ));
                    if !active["report"].is_null() || !data["fix"]["last"]["report"].is_null() {
                        rows.push((t("autotune.share"), run(&["fix", "report"])))
                    }
                    t("autotune.idle")
                }
            }
            _ => String::new(),
        };
        (summary, rows)
    }
}
