//! Offline service directory. Only explicitly named lists are read from disk.
use super::*;
const CATALOG: &str = include_str!("../../assets/catalog/services.txt");
fn query(text: &str) -> String {
    let key = text.trim().to_lowercase();
    match key.as_str() {
        "ватсап" | "ватсапп" | "вацап" | "вотсап" | "вотсапп" | "whats app" | "wa" => {
            "whatsapp"
        }
        "ютуб" | "ютьюб" | "ютуба" | "ютюб" => "youtube",
        "телеграм" | "телега" | "телеграмм" => "telegram",
        "дискорд" => "discord",
        "инстаграм" | "инста" => "instagram",
        "тикток" | "тик ток" => "tiktok",
        "чатгпт" | "chatgpt" => "openai",
        "спотифай" => "spotify",
        "твиттер" => "twitter",
        "нетфликс" => "netflix",
        "сигнал" => "signal",
        _ => return key,
    }
    .into()
}
fn directory() -> impl Iterator<Item = (&'static str, &'static str)> {
    CATALOG.lines().skip(1).filter_map(|s| s.split_once(' '))
}
pub(super) fn find(ctx: &Context, text: &str) -> Result<Value> {
    let key = query(text);
    ensure!((2..=253).contains(&key.len()), "Expected a service name");
    let mut matches = Vec::new();
    for (name, entries) in directory() {
        let score = if name == key {
            0
        } else if name.starts_with(&key) {
            1
        } else if name.contains(&key) {
            2
        } else if key.contains('.')
            && entries
                .split_whitespace()
                .any(|d| key == d || key.strip_suffix(d).is_some_and(|p| p.ends_with('.')))
        {
            3
        } else {
            continue;
        };
        matches.push((score, name, entries));
    }
    matches.sort_unstable();
    let mut result = vec![];
    for (_, name, entries) in matches.into_iter().take(10) {
        result.push(json!({"name":name,"domains":entries.split_whitespace().collect::<Vec<_>>()}));
    }
    // A maintained or customized list has priority over the upstream snapshot.
    if let Some(name) = available_lists(ctx)?
        .into_iter()
        .find(|n| n.eq_ignore_ascii_case(&key))
    {
        let (domains, networks) = split_lists(ctx, std::slice::from_ref(&name))?;
        result.insert(
            0,
            json!({"name":name,"local":true,"domains":domains,"networks":networks}),
        );
    }
    Ok(json!(result))
}
pub(super) fn import(ctx: &Context, name: &str, live: bool) -> Result<Value> {
    let (_, entries) = directory()
        .find(|(service, _)| *service == name)
        .context("Unknown service")?;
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
