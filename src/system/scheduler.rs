//! Task Scheduler input and HKCU Path transformations, kept independent of
//! Windows APIs so the same fixtures exercise them on either build host.
use anyhow::{Result, ensure};

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn tag<'a>(xml: &'a str, name: &str) -> Option<&'a str> {
    xml.split_once(&format!("<{name}>"))?
        .1
        .split_once(&format!("</{name}>"))
        .map(|(text, _)| text.trim())
}

pub(super) fn registered_target(xml: &str) -> (String, String) {
    let value = |name| {
        tag(xml, name)
            .unwrap_or_default()
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&")
    };
    (value("Command"), value("Arguments"))
}

pub(super) fn arguments(root: &str, service: bool, desktop: bool) -> Result<String> {
    ensure!(
        !root.contains('"') && !root.chars().any(char::is_control),
        "Invalid working directory"
    );
    // CommandLineToArgvW consumes a backslash for each escaped closing quote.
    let trailing = &root[root.trim_end_matches('\\').len()..];
    let mode = if service {
        "service run"
    } else if desktop {
        "--tray"
    } else {
        "--headless"
    };
    Ok(format!("--root \"{root}{trailing}\" {mode}"))
}

pub(super) fn task_xml(exe: &str, root: &str, args: &str, user: Option<&str>) -> String {
    let (desc, trigger, user, logon) = match user {
        Some(account) => {
            let account = escape(account);
            (
                "Chimera",
                format!(
                    "<LogonTrigger><Enabled>true</Enabled><UserId>{account}</UserId></LogonTrigger>"
                ),
                account,
                "InteractiveToken",
            )
        }
        None => (
            "Chimera background service",
            "<BootTrigger><Enabled>true</Enabled></BootTrigger>".into(),
            "S-1-5-18".into(),
            "ServiceAccount",
        ),
    };
    let exe = escape(exe);
    let args = escape(args);
    let root = escape(root);
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>{desc}</Description></RegistrationInfo>
  <Triggers>{trigger}</Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>{logon}</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>{args}</Arguments>
      <WorkingDirectory>{root}</WorkingDirectory>
    </Exec>
  </Actions>
</Task>
"#
    )
}

pub(super) fn edit_path(
    value: &str,
    dir: &str,
    action: &str,
    expand: impl Fn(&str) -> String,
) -> Result<(bool, Option<String>)> {
    ensure!(
        !dir.contains(';'),
        "A PATH directory cannot contain semicolons"
    );
    let normalize = |path: &str| {
        expand(path.trim().trim_matches('"'))
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    let target = normalize(dir);
    let mut present = false;
    let kept: Vec<_> = value
        .split(';')
        .filter(|item| {
            if normalize(item) == target {
                present = true;
                false
            } else {
                true
            }
        })
        .collect();
    let result = match action {
        "add" if !present => Some(format!(
            "{value}{}{dir}",
            if value.is_empty() || value.ends_with(';') {
                ""
            } else {
                ";"
            }
        )),
        "remove" if present => Some(kept.join(";")),
        _ => None,
    };
    Ok((present, result))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_launch_modes_and_xml_escaping() -> Result<()> {
        let root = r"C:\Program Files\A&B";
        let exe = format!(r"{root}\Chimera.exe");
        let args = arguments(root, false, true)?;
        let xml = task_xml(&exe, root, &args, Some(r"W\A&B"));
        assert!(xml.contains(r"<UserId>W\A&amp;B</UserId>"));
        assert!(xml.contains("<LogonTrigger>"));
        assert!(xml.contains("InteractiveToken"));
        assert!(args.ends_with("--tray"));
        assert_eq!(
            registered_target(&xml.replace('"', "&quot;")),
            (exe.clone(), args)
        );
        let xml = task_xml(&exe, root, &arguments(root, true, true)?, None);
        assert!(xml.contains("<BootTrigger>"));
        assert!(xml.contains("S-1-5-18"));
        assert!(xml.contains("ServiceAccount"));
        assert!(xml.contains("service run"));
        assert_eq!(
            arguments("C:\\", false, false)?,
            r#"--root "C:\\" --headless"#
        );
        assert!(arguments("C:\n", false, false).is_err());
        Ok(())
    }
    #[test]
    fn registry_preserves_unknown_entries_and_removes_all_matches() -> Result<()> {
        let path = r#"%TOOLS%; "C:\APP\" ;%ROOT%/app;D:\Data"#;
        let expand = |x: &str| x.replace("%ROOT%", "C:");
        assert_eq!(edit_path(path, r"C:\app", "add", expand)?, (true, None));
        assert_eq!(
            edit_path(path, r"C:\app", "remove", expand)?.1.as_deref(),
            Some(r"%TOOLS%;D:\Data")
        );
        assert_eq!(
            edit_path("", r"C:\app", "add", expand)?.1.as_deref(),
            Some(r"C:\app")
        );
        assert!(edit_path("", r"C:\abc;D:\other", "add", expand).is_err());
        Ok(())
    }
}
