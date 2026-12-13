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
    style::{Color, Print, ResetColor, SetBackgroundColor, SetForegroundColor},
    terminal::{self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen},
};
use std::{io::Write, time::Duration};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const ACCENT: Color = Color::Cyan;
const MUTED: Color = Color::DarkGrey;
const LOGO: [&str; 5] = [
    "   .---.    ____   _  _   ___  __   __  ____   ____      _ ",
    "  / .-. \\  / ___| | || | |_ _| | \\ / | | ___| |  _ \\    / \\",
    " / /_/_/ | |     | __ |  | |  |  V  | | _|   | |_) |  / _ \\",
    " \\ \\     | |___  | || |  | |  | | | | | |__  |  _ <  / ___ \\",
    "  \\___/   \\____| |_||_| |___| |_| |_| |____| |_| \\_\\ /_/   \\_\\",
];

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
        while !app.quit {
            dirty |= app.tick();
            let (cols, rows) = terminal::size()?;
            if dirty {
                let frame = draw(&mut app, cols as usize, rows as usize)?;
                let mut out = io::stdout().lock();
                out.write_all(&frame)?;
                out.flush()?;
                dirty = false;
            }
            if event::poll(Duration::from_millis(75))? {
                match event::read()? {
                    Event::Key(key) if key.kind != KeyEventKind::Release => {
                        app.key(key, (rows as usize).saturating_sub(6).max(1))
                    }
                    Event::Paste(text) => app.paste(&text),
                    Event::Resize(..) => {}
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
    bytes: Vec<u8>,
    width: usize,
    height: usize,
    cursor: Option<(u16, u16)>,
}

impl Frame {
    fn row(&mut self, y: usize, color: Color, text: &str, selected: bool) -> io::Result<()> {
        if y >= self.height {
            return Ok(());
        }
        let mut line = cut(&clean(text), 0, self.width);
        queue!(self.bytes, MoveTo(1, y as u16))?;
        if selected {
            line.push_str(&" ".repeat(self.width.saturating_sub(line.width())));
            queue!(
                self.bytes,
                SetForegroundColor(Color::Black),
                SetBackgroundColor(ACCENT)
            )?;
        } else {
            queue!(self.bytes, SetForegroundColor(color))?
        }
        queue!(self.bytes, Print(line), ResetColor)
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
            self.text(top + i, Color::Reset, line)?
        }
        Ok(())
    }
}

fn draw(app: &mut App<'_>, cols: usize, rows: usize) -> io::Result<Vec<u8>> {
    let mut f = Frame {
        bytes: Vec::new(),
        width: cols.saturating_sub(2),
        height: rows,
        cursor: None,
    };
    queue!(f.bytes, Hide, ResetColor, Clear(ClearType::All))?;
    if rows < 9 || cols < 24 {
        f.text(0, ACCENT, "Chimera  ·  24 × 9")?;
        return Ok(f.bytes);
    }
    let trial = &app.data["trial"]["active"];
    let bottom = if trial["id"].is_string() {
        rows - 3
    } else {
        rows - 2
    };
    let indicator = if app.pending() {
        "…"
    } else if app.connected {
        "●"
    } else {
        "○"
    };
    let title = match &app.mode {
        Mode::Editor(name) => app.t("editor.title").replace("{name}", name),
        Mode::Console => app.t("console.title"),
        Mode::Report(title, _, _) => title.clone(),
        _ => app.title(app.section),
    };
    f.text(
        0,
        ACCENT,
        &format!(" C H I M E R A   {indicator}   {title}"),
    )?;
    f.text(1, MUTED, &"─".repeat(f.width))?;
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
            f.text(2, Color::Reset, &app.prompt_title(*p))?;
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
                        if n == y { ACCENT } else { Color::Reset },
                        &format!("{:>5}  {text}", n + 1),
                    )?;
                }
                if draft.dirty() {
                    f.text(1, Color::Yellow, " *")?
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
        _ => {
            let home = app.section == "home" && matches!(app.mode, Mode::Menu);
            let mut y = 2;
            if home && rows >= 24 && f.width >= 65 {
                for line in LOGO {
                    f.text(y, ACCENT, line)?;
                    y += 1
                }
                y += 1;
            }
            let (summary, choices) = app.choices();
            for line in wrap(&summary, f.width)
                .iter()
                .take(if rows >= 16 { 2 } else { 1 })
            {
                f.text(y, Color::Reset, line)?;
                y += 1;
            }
            if rows >= 16 {
                y += 1
            }
            let h = bottom.saturating_sub(y + usize::from(home));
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
                    let mark = if app.selected == i { "›" } else { " " };
                    f.row(
                        y,
                        Color::Reset,
                        &format!(" {mark} {:>2}   {line}", i + 1),
                        app.selected == i,
                    )?;
                    y += 1
                }
            } else {
                f.text(y, MUTED, &app.t("app.empty"))?
            }
            if home {
                let section = SECTIONS[app.selected];
                let key = format!("menu.description.{section}");
                f.text(bottom - 1, ACCENT, &app.t(&key))?;
                "menu.keys.home"
            } else if matches!(app.mode, Mode::Hosts(..)) {
                "classic.picker_keys"
            } else if matches!(app.mode, Mode::Picker(..)) {
                "classic.choice_keys"
            } else {
                "menu.keys.section"
            }
        }
    };
    if bottom < rows - 2 {
        let status = label(
            app.ctx,
            "trial.status",
            &[
                ("target", string(&trial["target"])),
                ("seconds", &trial["seconds_left"].to_string()),
            ],
        );
        f.text(bottom, Color::Yellow, &status)?;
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
    f.text(
        rows - 2,
        if app.error { Color::Red } else { Color::Green },
        &note,
    )?;
    f.text(rows - 1, ACCENT, &app.t(keys))?;
    if let Some((x, y)) = f.cursor {
        queue!(f.bytes, MoveTo(x, y), Show)?
    }
    Ok(f.bytes)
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
    fn wraps_unicode_by_display_cells() {
        assert_eq!(wrap("тест界📦", 4), ["тест", "界📦"]);
        assert_eq!(cut("界é", 0, 2), "界");
    }
}
