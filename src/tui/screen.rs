//! Alternate-screen rendering. The RAII guard restores raw mode and cursor
//! even when rendering or terminal event processing fails.
use super::{
    editor::Buffer,
    menu::*,
    state::{App, Mode},
    *,
};
use crossterm::{
    cursor::{Hide, MoveTo, Show},
    event::{self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyEventKind},
    execute, queue,
    style::{
        Attribute, Color, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor,
    },
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{io::Write, time::Duration};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

// Keep the original Textual palette independent of the terminal's ANSI theme.
const fn rgb(hex: u32) -> Color {
    Color::Rgb {
        r: (hex >> 16) as u8,
        g: (hex >> 8) as u8,
        b: hex as u8,
    }
}
const BACKGROUND: Color = rgb(0x0d0e17);
const FOREGROUND: Color = rgb(0xe8eaf7);
const ACCENT: Color = rgb(0x818cf8);
const MUTED: Color = rgb(0x9ca3be);
const ERROR: Color = rgb(0xe5949e);
const WARNING: Color = rgb(0xe3bb6b);
const SUCCESS: Color = rgb(0x91c9a0);
// Two-by-four dot cells, sampled from assets/logo/chimera.svg.
const MARK: &str = "     ⢀⣠⣤⣤⣤⣤⣄⡀
   ⢠⣾⡿⠛⠋⢉⡉⠙⠛⢿⣷⡄
   ⣿⡟ ⣀⣴⣾⣷⣦⣀ ⢻⣿
  ⢠⣿⡇⠘⠿⠿⣿⣿⠿⠿⠃⢸⣿⡄
 ⢠⣾⡿⠁ ⢲⣾⣿⣿⣷⡶ ⠈⢿⣷⡄
⢰⣿⡏⠴⣶⡄ ⢙⠻⢿⣯⡄⢠⣶⠦⢹⣿⡆
⠘⢿⣧⣤⣿⠇⢰⣿⠛⠇⢸⣿⠸⣿⣤⣼⡿⠃
  ⠈⠁   ⠙⠷⠶⠟⠃  ⠈⠁";
const WORDMARK: &str = " ██████ ██   ██ ██ ███    ███ ███████ ██████   █████
██      ██   ██ ██ ████  ████ ██      ██   ██ ██   ██
██      ███████ ██ ██ ████ ██ █████   ██████  ███████
██      ██   ██ ██ ██  ██  ██ ██      ██  ██  ██   ██
 ██████ ██   ██ ██ ██      ██ ███████ ██   ██ ██   ██";
const HOME_WIDTH: usize = 74;

pub(super) struct Terminal;
impl Terminal {
    pub fn enter() -> Result<Self> {
        terminal::enable_raw_mode()?;
        let guard = Self;
        execute!(
            io::stdout(),
            EnterAlternateScreen,
            Hide,
            EnableBracketedPaste
        )?;
        Ok(guard)
    }
    pub fn run(&mut self, ctx: &Context) -> Result<()> {
        let mut app = App::new(ctx);
        let mut dirty = true;
        let mut previous = None;
        while !app.quit {
            dirty |= app.tick();
            if dirty {
                let (cols, rows) = terminal::size()?;
                let next = layout(&mut app, cols as usize, rows as usize)?;
                let frame = next.delta(previous.as_ref())?;
                previous = Some(next);
                let mut out = io::stdout().lock();
                out.write_all(&frame)?;
                out.flush()?;
                dirty = false;
            }
            if event::poll(Duration::from_millis(75))? {
                match event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => app.key(
                        key,
                        previous
                            .as_ref()
                            .map_or(16, |frame| frame.height.saturating_sub(6).max(1)),
                    ),
                    Event::Paste(text) => app.paste(&text),
                    Event::Resize(..) => previous = None,
                    _ => continue,
                }
                dirty = true;
            }
        }
        Ok(())
    }
}
impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            ResetColor,
            DisableBracketedPaste,
            Show,
            LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut result = Vec::new();
    for line in text.split('\n') {
        let mut used = 0;
        let mut part = String::new();
        for c in clean(line).chars() {
            let w = c.width().unwrap_or(0);
            if used + w > width && !part.is_empty() {
                result.push(std::mem::take(&mut part));
                used = 0;
            }
            part.push(c);
            used += w;
        }
        result.push(part);
    }
    result
}

fn wrap_words(text: &str, width: usize) -> Vec<String> {
    let mut out = vec![];
    for line in text.split('\n') {
        let mut buf = String::new();
        for word in line.split_whitespace() {
            if !buf.is_empty() && buf.width() + 1 + word.width() > width {
                out.push(std::mem::take(&mut buf));
            }
            if !buf.is_empty() {
                buf.push(' ');
            }
            buf.push_str(word);
        }
        out.push(buf);
    }
    out
}

fn cut(text: &str, left: usize, width: usize) -> String {
    let mut used = 0;
    let mut result = String::new();
    for c in text.chars().filter(|c| !c.is_control()) {
        let w = c.width().unwrap_or(0);
        if used + w > left + width {
            break;
        }
        if used >= left {
            result.push(c)
        }
        used += w
    }
    result
}

struct Frame {
    lines: Vec<Vec<u8>>,
    columns: usize,
    colors: bool,
    width: usize,
    left: usize,
    height: usize,
    cursor: Option<(u16, u16)>,
}

impl Frame {
    // Each line contains its own cursor position and styling. A selection
    // change over SSH only sends the changed rows, even with a large banner.
    fn delta(&self, previous: Option<&Self>) -> io::Result<Vec<u8>> {
        let before = previous.filter(|old| {
            old.height == self.height && old.columns == self.columns && old.colors == self.colors
        });
        let mut out = Vec::new();
        if before.is_none() {
            queue!(out, Hide, ResetColor)?;
            if self.colors {
                queue!(out, SetBackgroundColor(BACKGROUND))?;
            }
            queue!(out, Clear(ClearType::All))?;
        }
        for (y, line) in self.lines.iter().enumerate() {
            if before.is_some_and(|old| old.lines[y] == *line) {
                continue;
            }
            if out.is_empty() {
                queue!(out, Hide)?;
            }
            if before.is_some() {
                queue!(out, MoveTo(0, y as u16))?;
                if self.colors {
                    queue!(out, SetBackgroundColor(BACKGROUND))?;
                }
                queue!(out, Clear(ClearType::CurrentLine))?;
            }
            out.extend_from_slice(line);
        }
        if out.is_empty() && before.is_some_and(|old| old.cursor == self.cursor) {
            return Ok(out);
        }
        queue!(out, ResetColor)?;
        if let Some((x, y)) = self.cursor {
            queue!(out, MoveTo(x, y), Show)?;
        } else {
            queue!(out, Hide)?;
        }
        Ok(out)
    }
    fn row(&mut self, y: usize, color: Color, text: &str, selected: bool) -> io::Result<()> {
        if y >= self.height {
            return Ok(());
        }
        let bytes = &mut self.lines[y];
        let mut line = cut(&clean(text), 0, self.width);
        let (ink, paper) = if selected {
            line.push_str(&" ".repeat(self.width.saturating_sub(line.width())));
            (BACKGROUND, ACCENT)
        } else {
            (color, BACKGROUND)
        };
        queue!(bytes, MoveTo(self.left as u16, y as u16))?;
        if self.colors {
            queue!(bytes, SetForegroundColor(ink), SetBackgroundColor(paper))?;
        } else if selected {
            queue!(bytes, SetAttribute(Attribute::Reverse))?;
        }
        let bold = selected || y == 0 || color == ACCENT;
        if bold {
            queue!(bytes, SetAttribute(Attribute::Bold))?;
        }
        queue!(bytes, Print(line))?;
        if selected && !self.colors {
            queue!(bytes, SetAttribute(Attribute::NoReverse))?;
        }
        if bold {
            queue!(bytes, SetAttribute(Attribute::NormalIntensity))?;
        }
        Ok(())
    }
    fn text(&mut self, y: usize, color: Color, text: &str) -> io::Result<()> {
        self.row(y, color, text, false)
    }
    fn input(&mut self, y: usize, b: &Buffer, masked: bool) -> io::Result<()> {
        let cursor = if masked {
            b.text[..b.cursor].chars().count()
        } else {
            b.text[..b.cursor].width()
        };
        let value = if masked {
            "•".repeat(b.text.chars().count())
        } else {
            b.text.clone()
        };
        let start = cursor.saturating_sub(self.width.saturating_sub(4));
        let offset = cut(&value, 0, start).width();
        self.text(
            y,
            ACCENT,
            &format!(": {}", cut(&value, offset, self.width - 2)),
        )?;
        self.cursor = Some(((3 + cursor - offset).min(self.width) as u16, y as u16));
        Ok(())
    }
    fn block(
        &mut self,
        text: &str,
        top: usize,
        bottom: usize,
        scroll: &mut usize,
        follow: bool,
    ) -> io::Result<()> {
        let lines = wrap(text, self.width);
        let h = bottom.saturating_sub(top);
        let max = lines.len().saturating_sub(h);
        *scroll = if follow { max } else { (*scroll).min(max) };
        for (i, line) in lines.iter().skip(*scroll).take(h).enumerate() {
            self.text(top + i, FOREGROUND, line)?
        }
        Ok(())
    }
}

#[cfg(test)]
fn draw(app: &mut App<'_>, cols: usize, rows: usize) -> io::Result<Vec<u8>> {
    layout(app, cols, rows)?.delta(None)
}

fn home_panel(f: &mut Frame, app: &App<'_>) -> io::Result<()> {
    let cols = f.columns;

    let panel_left = f.left + HOME_WIDTH + 6;
    let main_left = f.left;
    f.left = panel_left;
    f.width = (cols - panel_left - 2).min(42);
    let en = app.ctx.lang == "en";
    f.text(3, ACCENT, if en { "MODULES" } else { "МОДУЛИ" })?;
    for (n, (group, title)) in [
        ("winws", "DPI"),
        ("proxy", if en { "Proxy" } else { "Прокси" }),
        ("tg", "Telegram"),
        ("hosts", "Hosts"),
    ]
    .iter()
    .enumerate()
    {
        let state = &app.data["status"][*group];
        let running = &state[if *group == "hosts" {
            "applied"
        } else {
            "running"
        }];
        let (mark, color, status) = match (app.connected, running.as_bool()) {
            (true, Some(true)) => ("●", SUCCESS, if en { "on" } else { "включено" }),
            (true, Some(false)) => ("○", FOREGROUND, if en { "off" } else { "выключено" }),
            _ => ("·", MUTED, "—"),
        };
        f.text(5 + n, color, &format!("{mark}  {title:<12} {status}"))?;
    }
    f.text(
        13,
        ACCENT,
        if en {
            "SHORTCUTS"
        } else {
            "БЫСТРЫЙ ДОСТУП"
        },
    )?;
    for (n, (key, ru, english)) in [
        ("/", "Найти сервис", "Find service"),
        ("Ctrl+F", "Автонастройка", "Auto-setup"),
        ("Ctrl+E", "Маршрут домена", "Explain route"),
        (":", "Командная строка", "Command line"),
        ("F5", "Обновить", "Refresh"),
        ("?", "Все клавиши", "All shortcuts"),
    ]
    .into_iter()
    .enumerate()
    {
        f.text(
            15 + n,
            FOREGROUND,
            &format!("{key:<9}{}", if en { english } else { ru }),
        )?;
    }
    f.left = main_left;
    f.width = HOME_WIDTH;
    Ok(())
}

fn home_header(f: &mut Frame, app: &App<'_>, mut y: usize) -> io::Result<usize> {
    let (cols, rows) = (f.columns, f.height);

    f.left = if cols >= 119 {
        (cols.saturating_sub(121) / 2).max(4)
    } else if cols >= 78 {
        3
    } else if cols >= 42 {
        2
    } else {
        1
    };
    f.width = HOME_WIDTH.min(cols.saturating_sub(f.left * 2));
    if cols >= 119 && rows >= 26 {
        home_panel(f, app)?;
    }
    if rows >= 24 && f.width >= 40 {
        let left = f.left;
        let width = f.width;
        for (n, line) in MARK.lines().enumerate() {
            f.text(y + n, FOREGROUND, line)?;
        }
        f.left += 19;
        f.width -= 19;
        let word_width = WORDMARK
            .lines()
            .map(UnicodeWidthStr::width)
            .max()
            .unwrap_or(0);
        let tagline = app.t("menu.tagline");
        if f.width >= word_width {
            for (n, line) in WORDMARK.lines().enumerate() {
                f.text(y + 1 + n, ACCENT, line)?;
            }
            f.left += word_width.saturating_sub(tagline.width()) / 2;
            f.text(y + 7, MUTED, &tagline)?;
        } else {
            let compact = "C H I M E R A";
            let origin = f.left;
            f.left = origin + f.width.saturating_sub(compact.width()) / 2;
            f.text(y + 2, ACCENT, compact)?;
            for (n, line) in wrap_words(&tagline, f.width).iter().take(3).enumerate() {
                f.left = origin + f.width.saturating_sub(line.width()) / 2;
                f.text(y + 4 + n, MUTED, line)?;
            }
        }
        f.left = left;
        f.width = width;
        y += 9;
    } else if rows >= 18 {
        f.text(y, ACCENT, "C H I M E R A")?;
        y += 2;
    }
    Ok(y)
}

fn draw_menu(
    f: &mut Frame,
    app: &mut App<'_>,
    home: bool,
    bottom: usize,
) -> io::Result<&'static str> {
    let rows = f.height;

    let mut y = if home && (24..=26).contains(&rows) {
        1
    } else {
        2
    };
    if home {
        y = home_header(f, app, y)?;
    }
    let (summary, choices) = app.choices();
    let limit = if rows >= 16 { 2 } else { 1 };
    for line in wrap_words(&summary, f.width).iter().take(limit) {
        f.text(y, FOREGROUND, line)?;
        y += 1;
    }
    if rows >= 16 {
        y += 1
    }
    let description = if home {
        let key = format!(
            "menu.description.{}",
            SECTIONS[app.selected.min(SECTIONS.len() - 1)]
        );
        wrap_words(&app.t(&key), f.width)
    } else {
        Vec::new()
    };
    let space = bottom.saturating_sub(y);
    let gap = usize::from(home && space > choices.len() + 1);
    let desc_rows = description
        .len()
        .min(2)
        .min(space.saturating_sub(gap + choices.len().min(9)));
    let h = space.saturating_sub(gap + desc_rows);
    if app.section == "strategies"
        && matches!(app.mode, Mode::Menu)
        && choices.len() == 2
        && app.selected >= 2
        && app.data["strategies"].is_array()
    {
        app.selected = 0;
    }
    if !choices.is_empty() {
        app.selected = app.selected.min(choices.len() - 1);
        app.scroll = app
            .scroll
            .min(app.selected)
            .max((app.selected + 1).saturating_sub(h));
        for (i, (line, _)) in choices.iter().enumerate().skip(app.scroll).take(h) {
            let label = if home {
                format!("  {}  {line}", i + 1)
            } else {
                format!(" {:>2}  {line}", i + 1)
            };
            f.row(y, FOREGROUND, &label, app.selected == i)?;
            y += 1
        }
    } else {
        f.text(y, MUTED, &app.t("app.empty"))?
    }
    let hints = if home {
        y += gap;
        for line in description.iter().take(desc_rows) {
            f.text(y, MUTED, line)?;
            y += 1;
        }
        "menu.keys.home"
    } else if matches!(app.mode, Mode::Hosts(..)) {
        "classic.picker_keys"
    } else if matches!(app.mode, Mode::Picker(..)) {
        "classic.choice_keys"
    } else {
        "menu.keys.section"
    };
    Ok(hints)
}

fn key_hints(app: &App<'_>, home: bool, keys: &str, width: usize) -> String {
    let mut hints = app.t(keys);
    if matches!(app.mode, Mode::Console) {
        hints = format!(
            "Tab  {}   {hints}",
            if app.ctx.lang == "en" {
                "complete"
            } else {
                "дополнить"
            }
        );
    }
    if home && width >= 106 {
        hints.push_str(if app.ctx.lang == "ru" {
            "   / поиск   Ctrl+F автонастройка"
        } else {
            "   / search   Ctrl+F auto-setup"
        });
    }
    if app.section == "lists" && matches!(app.mode, Mode::Menu) {
        hints = if app.ctx.lang == "en" {
            "/ find   E edit   Enter actions   Esc back".into()
        } else {
            "/ поиск   E редактор   Enter действия   Esc назад".into()
        };
    }
    if home && (53..106).contains(&width) {
        hints = if app.ctx.lang == "ru" {
            "↑↓ выбор  Enter открыть  / поиск  : CLI  ?  Q выход"
        } else {
            "↑↓ select  Enter open  / search  : CLI  ?  Q quit"
        }
        .into();
    }
    if !home && hints.width() > width {
        let short = match app.mode {
            Mode::Confirm(..) => "Y / N   Esc",
            Mode::Prompt(..) => "Enter   Esc",
            Mode::Editor(..) => "Ctrl+S   Esc",
            Mode::Console => "Tab  ↑↓  Enter  Esc",
            Mode::Report(..) => "↑↓  PgUp/PgDn  Esc",
            Mode::Hosts(..) => "↑↓  Space  Enter  Esc",
            Mode::Menu if app.section == "logs" => "1–3  ↑↓  End  Esc",
            Mode::Menu if app.section == "lists" => "↑↓  /  E  Enter  Esc",
            Mode::Menu if app.section == "strategies" => "↑↓  /  Enter  Esc",
            _ => "↑↓  Enter  Esc  ?",
        };
        return short.to_owned();
    }
    if hints.width() > width && home {
        hints = if width < 43 {
            "↑↓   Enter   :   ?   Q".to_owned()
        } else if app.ctx.lang == "ru" {
            "↑↓ выбор  Enter открыть  : CLI  ?  Q выход".to_owned()
        } else {
            "↑↓ select  Enter open  : CLI  ?  Q quit".to_owned()
        };
    }
    hints
}

fn layout(app: &mut App<'_>, cols: usize, rows: usize) -> io::Result<Frame> {
    let mut f = Frame {
        lines: vec![vec![]; rows],
        columns: cols,
        colors: std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty()),
        width: cols.saturating_sub(2),
        left: 1,
        height: rows,
        cursor: None,
    };
    if rows < 9 || cols < 24 {
        f.text(0, ACCENT, "Chimera  ·  24 × 9")?;
        return Ok(f);
    }
    let bottom = if app.data["trial"]["active"]["id"].is_string() {
        rows - 3
    } else {
        rows - 2
    };
    let home = app.section == "home" && matches!(app.mode, Mode::Menu);
    let connected = app.t("textual_app.connected_to_chimera");
    let link = if app.connected {
        connected.clone()
    } else if app.error {
        app.t("textual_app.no_connection_to_chimera")
    } else {
        app.t("textual_app.connecting_to_chimera")
    };
    let title = match &app.mode {
        Mode::Editor(name) => app.t("editor.title").replace("{name}", name),
        Mode::Console => app.t("console.title"),
        Mode::Report(title, _, _) => title.clone(),
        _ => app.title(app.section),
    };
    let header = format!("Chimera {} / {title} · {link}", crate::VERSION);
    let header = if header.width() <= f.width {
        header
    } else {
        format!(
            "Chimera / {title}  {}",
            if app.connected { "●" } else { "○" }
        )
    };
    f.text(
        0,
        if app.error && !app.connected {
            ERROR
        } else {
            ACCENT
        },
        &header,
    )?;
    let keys = match &app.mode {
        Mode::Report(_, text, retry) => {
            f.block(text, 2, bottom, &mut app.scroll, false)?;
            if retry.is_some() {
                "route.keys"
            } else {
                "screens.esc_to_close"
            }
        }
        Mode::Confirm(text, _) => {
            f.block(text, 2, bottom, &mut app.scroll, false)?;
            "classic.confirm"
        }
        Mode::Prompt(p, buffer) => {
            f.text(2, FOREGROUND, &app.prompt_title(*p))?;
            f.input(4, buffer, false)?;
            "classic.input_keys"
        }
        Mode::Console => {
            let transcript = app
                .console
                .output
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            f.block(&transcript, 2, bottom - 1, &mut app.scroll, app.follow)?;
            f.input(bottom - 1, &app.console.input, app.console.masked)?;
            if app.console.focus_output {
                f.cursor = None
            }
            "console.keys"
        }
        Mode::Editor(name) => {
            if let Some(draft) = app.drafts.get(name) {
                let buffer = &draft.buffer;
                let (y, x) = buffer.position();
                let h = bottom - 2;
                let start = y.saturating_sub(h - 1);
                let width = f.width - 7;
                let left = x.saturating_sub(width - 1);
                for (i, line) in buffer.text.split('\n').skip(start).take(h).enumerate() {
                    let n = start + i;
                    let text = cut(line, left, width);
                    f.text(
                        2 + i,
                        if n == y { ACCENT } else { FOREGROUND },
                        &format!("{:>5}  {text}", n + 1),
                    )?;
                }
                if draft.dirty() {
                    f.text(1, WARNING, " *")?
                }
                f.cursor = Some(((8 + x - left) as u16, (2 + y - start) as u16));
            }
            "editor.keys"
        }
        Mode::Menu if app.section == "logs" => {
            f.text(2, ACCENT, app.log)?;
            let lines = names(&app.data["logs"]["lines"]).join("\n");
            f.block(&lines, 3, bottom, &mut app.scroll, app.follow)?;
            "menu.keys.log"
        }
        _ => draw_menu(&mut f, app, home, bottom)?,
    };
    f.left = 1;
    f.width = cols - 2;
    if bottom < rows - 2 {
        let trial = &app.data["trial"]["active"];
        let status = label(
            app.ctx,
            "trial.status",
            &[
                ("target", string(&trial["target"])),
                ("seconds", &trial["seconds_left"].to_string()),
            ],
        );
        f.text(bottom, WARNING, &status)?;
    }
    let active = &app.data["fix"]["active"];
    let note = if !app.error && active["phase"] == "running" && app.section != "fix" {
        app.t("autotune.running").replace(
            "{progress}",
            &console::render(&active["current"]).replace('\n', " · "),
        )
    } else {
        app.note.clone()
    };
    if note != connected && !note.is_empty() {
        f.text(
            rows - 2,
            if app.error {
                ERROR
            } else if app.pending() {
                MUTED
            } else {
                SUCCESS
            },
            &note,
        )?;
    }
    let hints = key_hints(app, home, keys, f.width);
    f.text(rows - 1, ACCENT, &hints)?;
    Ok(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    #[test]
    fn all_sections_render_in_both_languages_and_small_terminals() {
        for lang in ["ru", "en"] {
            let mut ctx = Context::new(".".into());
            ctx.lang = lang.into();
            let mut app = App::new(&ctx);
            app.connected = true;
            for section in SECTIONS.into_iter().chain(["home", "fix"]) {
                app.section = section;
                for (w, h) in [(12, 5), (24, 9), (46, 14), (80, 25), (120, 45)] {
                    let bytes = draw(&mut app, w, h).unwrap();
                    let frame = String::from_utf8_lossy(&bytes);
                    assert!(!frame.contains("tui."), "{section} {frame}");
                }
            }
        }
    }
    #[test]
    fn masked_input_and_untrusted_output_do_not_escape_to_terminal() {
        let ctx = Context::new(".".into());
        let mut a = App::new(&ctx);
        a.key(KeyEvent::new(KeyCode::Char(':'), KeyModifiers::NONE), 14);
        a.console.emit("unsafe\x1b]52;abc\u{7}");
        a.paste("tg config --secret PRIVATE");
        let frame = String::from_utf8(draw(&mut a, 100, 24).unwrap()).unwrap();
        assert!(!frame.contains("PRIVATE"));
        assert!(!frame.contains("\x1b]52"));
        assert!(frame.contains("unsafe"));
    }
    #[test]
    fn cursor_moves_only_send_changed_rows() {
        let ctx = Context::new(".".into());
        let mut app = App::new(&ctx);
        let a = layout(&mut app, 124, 32).unwrap();
        let initial = a.delta(None).unwrap();
        assert!(String::from_utf8_lossy(&initial).contains("⢿⣷⡄"));
        assert!(a.delta(Some(&a)).unwrap().is_empty());
        app.selected = 1;
        let b = layout(&mut app, 124, 32).unwrap();
        let diff = b.delta(Some(&a)).unwrap();
        assert!(!diff.is_empty() && diff.len() < initial.len() / 2);
        assert!(!String::from_utf8_lossy(&diff).contains("⢿⣷⡄"));
        let small = layout(&mut app, 48, 14).unwrap();
        assert_eq!(small.delta(Some(&b)).unwrap(), small.delta(None).unwrap());
    }
    #[test]
    fn wraps_unicode_by_display_cells() {
        assert_eq!(wrap("тест界📦", 4), ["тест", "界📦"]);
        assert_eq!(cut("界é", 0, 2), "界");
    }
}
