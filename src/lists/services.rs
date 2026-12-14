//! Offline service directory. Search the bundled names before reading a matching local list.
use super::*;

const CATALOG: &str = include_str!("../../assets/catalog/services.txt");

// A product alias points to an existing list. Never synthesize a union of
// sibling services just because they share infrastructure.
fn service_name(text: &str) -> String {
    let key = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join("-")
        .to_lowercase();
    match key.as_str() {
        "ватсап" | "ватсапп" | "вацап" | "вотсап" | "вотсапп" | "ват-сап" | "whats-app" | "wa" => {
            "whatsapp"
        }
        "ютуб"
        | "ютьюб"
        | "ютуба"
        | "ютюб"
        | "ютуб-музыка"
        | "ютуб-мьюзик"
        | "ютуб-музик"
        | "youtube-music"
        | "youtubemusic"
        | "yt-music"
        | "yt" => "youtube",
        "телеграм" | "телега" | "телеграмм" | "тг" | "tg" => "telegram",
        "дискорд" => "discord",
        "инстаграм" | "инста" => "instagram",
        "тикток" | "тик-ток" | "tik-tok" => "tiktok",
        "чатгпт" | "чат-гпт" | "чат-gpt" | "chatgpt" | "chat-gpt" | "open-ai" => {
            "openai"
        }
        "спотифай" => "spotify",
        "твиттер" => "twitter",
        "нетфликс" => "netflix",
        "сигнал" => "signal",
        "стим" => "steam",
        "зум" => "zoom",
        "твич" => "twitch",
        "гитхаб" | "гит-хаб" | "git-hub" => "github",
        "клауд" | "клод" | "claude" => "anthropic",
        "джемини" | "gemini" => "google-gemini",
        "эпл-мьюзик" | "applemusic" => "apple-music",
        _ => return key,
    }
    .into()
}

fn directory() -> impl Iterator<Item = (&'static str, &'static str)> {
    CATALOG.lines().skip(1).filter_map(|s| s.split_once(' '))
}

pub(super) fn host_query(text: &str) -> Option<String> {
    // Parse the host only; the path, user info and query never participate in a match.
    let url = if text.contains("://") {
        url::Url::parse(text).ok()?
    } else {
        url::Url::parse(&format!(
            "https://{}",
            text.strip_prefix("//").unwrap_or(text)
        ))
        .ok()?
    };
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.domain()?.trim_end_matches('.');
    (host.contains('.') && host.len() <= 253 && !host.split('.').any(str::is_empty))
        .then(|| host.to_owned())
}

fn suffix_length(host: &str, entries: &str) -> Option<usize> {
    entries
        .split_ascii_whitespace()
        .filter(|domain| {
            host.strip_suffix(domain)
                .is_some_and(|s| s.is_empty() || s.ends_with('.'))
        })
        .map(str::len)
        .max()
}

pub(super) fn find(ctx: &Context, text: &str) -> Result<Value> {
    let text = text.trim();
    ensure!(
        !text.is_empty() && text.len() <= 4096,
        if ctx.lang == "en" {
            "Enter a service name or domain"
        } else {
            "Введите название сервиса или домен"
        }
    );
    let address = text.contains(['.', '/', ':', '@', '?', '#']);
    let key = if address {
        let Some(host) = host_query(text) else {
            return Ok(json!([]));
        };
        host
    } else {
        service_name(text)
    };
    let mut matches = Vec::new();
    for (name, entries) in directory() {
        let score = if name == key {
            (0, 0, 0)
        } else if address {
            // Prefer a product-specific list over a large parent category.
            let Some(len) = suffix_length(&key, entries) else {
                continue;
            };
            (
                1,
                usize::MAX - len,
                entries.split_ascii_whitespace().count(),
            )
        } else if key.len() > 1 && name.starts_with(&key) {
            (1, 0, 0)
        } else if key.len() > 1 && name.contains(&key) {
            (2, 0, 0)
        } else {
            continue;
        };
        matches.push((score, name, entries));
    }
    matches.sort_unstable();
    let mut result = vec![];
    let local = available_lists(ctx)?;
    // A maintained list wins by name. When looking up a hostname, only
    // suggest that local variant if its current rules actually cover it.
    let exact = local
        .iter()
        .find(|n| n.eq_ignore_ascii_case(text))
        .or_else(|| local.iter().find(|n| n.eq_ignore_ascii_case(&key)));
    let candidate = exact.or_else(|| {
        if !address {
            return None;
        }
        let (_, service, _) = matches.first()?;
        local.iter().find(|n| n.eq_ignore_ascii_case(service))
    });
    if let Some(name) = candidate {
        let (domains, networks) = split_lists(ctx, std::slice::from_ref(name))?;
        if exact.is_some() || covered_by(&key, &domains) {
            result.push(json!({"name":name,"local":true,"domains":domains,"networks":networks}));
        }
    }
    for (_, name, entries) in matches.into_iter().take(10) {
        result.push(
            json!({"name":name,"domains":entries.split_ascii_whitespace().collect::<Vec<_>>()}),
        );
    }
    Ok(Value::Array(result))
}

pub(super) fn import(ctx: &Context, name: &str, live: bool) -> Result<Value> {
    let (_, entries) = directory()
        .find(|(service, _)| *service == name)
        .with_context(|| {
            if ctx.lang == "en" {
                "Unknown catalog ID. Use chimera lists find to get the exact name."
            } else {
                "Такого имени нет в каталоге. Уточните имя через chimera lists find."
            }
        })?;
    let text = format!(
        "{}\n{}\n",
        CATALOG.lines().next().unwrap_or_default(),
        entries.replace(' ', "\n")
    );
    let _lock = lock(ctx)?;
    save_locked(ctx, name, &text, Expected::Missing, live)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn search_offline_never_overwrites_a_profile() -> Result<()> {
        let d = tempfile::tempdir()?;
        let c = Context::new(d.path().into());
        assert_eq!(find(&c, "Ватсап")?[0]["name"], "whatsapp");
        assert!(
            find(&c, "web.whatsapp.com")?
                .as_array()
                .unwrap()
                .iter()
                .any(|s| s["name"] == "whatsapp")
        );
        assert!(!d.path().join("lists").exists());
        import(&c, "whatsapp", false)?;
        assert!(load_list(&c, "whatsapp")?.contains(&"whatsapp.net".into()));
        assert!(import(&c, "whatsapp", false).is_err());
        assert_eq!(find(&c, "WhatsApp")?[0]["local"], true);
        assert!(import(&c, "../config", false).is_err());
        Ok(())
    }
}
