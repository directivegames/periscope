//! The launchd file that runs the host as a service on macOS.
//!
//! It is an agent for `/Library/LaunchAgents`, so launchd starts one copy
//! at the login window, as root, and one in each user's session, as that
//! user. Only text is made here; the host writes and loads the file, and
//! the viewer reads it to see what the service runs.

/// The agent's name in launchd.
pub const LABEL: &str = "io.github.directivegames.periscope.host";

/// Where the agent's file goes.
pub const AGENT_FILE: &str = "/Library/LaunchAgents/io.github.directivegames.periscope.host.plist";

/// The service's folder: identity, paired viewers, pairing code and log,
/// shared by every copy of its host.
pub const DATA_DIR: &str = "/Library/Application Support/periscope";

/// The host's option that says the service started it. The agent's command
/// line is the program, this, and then the host options given to install.
pub const HELPER_FLAG: &str = "--service-helper";

/// Builds the agent's property list. `args` is the whole command line, the
/// program first. Both output streams go to `log`.
///
/// launchd starts the host again if it fails, but not after it quits on
/// purpose. Files it makes can be read and written by its group, so the
/// copies of the host for different users can share the service's folder.
pub fn agent_plist(label: &str, args: &[String], log: &str) -> String {
    let mut text = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Written by `periscope-host service install`; `service uninstall` removes it. -->
<plist version="1.0">
<dict>
"#,
    );
    key(&mut text, "Label");
    string(&mut text, 1, label);
    key(&mut text, "ProgramArguments");
    text.push_str("\t<array>\n");
    for arg in args {
        string(&mut text, 2, arg);
    }
    text.push_str("\t</array>\n");
    key(&mut text, "LimitLoadToSessionType");
    text.push_str("\t<array>\n");
    string(&mut text, 2, "Aqua");
    string(&mut text, 2, "LoginWindow");
    text.push_str("\t</array>\n");
    key(&mut text, "RunAtLoad");
    text.push_str("\t<true/>\n");
    key(&mut text, "KeepAlive");
    text.push_str("\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n");
    key(&mut text, "ThrottleInterval");
    text.push_str("\t<integer>10</integer>\n");
    key(&mut text, "ProcessType");
    string(&mut text, 1, "Interactive");
    // 0o007: no access for others, full access for the group.
    key(&mut text, "Umask");
    text.push_str("\t<integer>7</integer>\n");
    key(&mut text, "StandardOutPath");
    string(&mut text, 1, log);
    key(&mut text, "StandardErrorPath");
    string(&mut text, 1, log);
    text.push_str("</dict>\n</plist>\n");
    text
}

/// Reads the command line back from a file [`agent_plist`] wrote: the
/// strings in the array after `ProgramArguments`. `None` if there is none.
pub fn program_arguments(plist: &str) -> Option<Vec<String>> {
    let start = plist.find("<key>ProgramArguments</key>")?;
    let rest = &plist[start..];
    // The end is looked for after the start, so a damaged file cannot
    // make the slice run backwards.
    let rest = &rest[rest.find("<array>")? + "<array>".len()..];
    let array = &rest[..rest.find("</array>")?];
    let mut args = Vec::new();
    let mut remaining = array;
    while let Some(open) = remaining.find("<string>") {
        let value = &remaining[open + "<string>".len()..];
        let close = value.find("</string>")?;
        args.push(unescape(&value[..close]));
        remaining = &value[close + "</string>".len()..];
    }
    (!args.is_empty()).then_some(args)
}

fn key(text: &mut String, name: &str) {
    text.push_str(&format!("\t<key>{name}</key>\n"));
}

fn string(text: &mut String, depth: usize, value: &str) {
    text.push_str(&"\t".repeat(depth));
    text.push_str("<string>");
    text.push_str(&escape(value));
    text.push_str("</string>\n");
}

/// Escapes text for XML.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c => out.push(c),
        }
    }
    out
}

/// Undoes [`escape`].
fn unescape(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plist() -> String {
        agent_plist(
            "io.example.host",
            &[
                "/Applications/periscope.app/Contents/MacOS/periscope-host".to_string(),
                "--service-helper".to_string(),
                "--name".to_string(),
                "Tom & Jerry's <Mac>".to_string(),
            ],
            "/Library/Application Support/periscope/host.log",
        )
    }

    #[test]
    fn the_command_line_keeps_its_order() {
        let text = plist();
        let program = text.find("periscope-host</string>").unwrap();
        let helper = text.find("--service-helper").unwrap();
        let name = text.find("--name").unwrap();
        assert!(program < helper && helper < name);
    }

    #[test]
    fn arguments_are_escaped_for_xml() {
        let text = plist();
        assert!(text.contains("<string>Tom &amp; Jerry&apos;s &lt;Mac&gt;</string>"));
        assert!(!text.contains("Jerry's"));
    }

    #[test]
    fn the_agent_runs_at_the_login_window_and_in_user_sessions() {
        let text = plist();
        assert!(text.contains("<key>LimitLoadToSessionType</key>"));
        assert!(text.contains("<string>Aqua</string>"));
        assert!(text.contains("<string>LoginWindow</string>"));
    }

    #[test]
    fn the_agent_restarts_only_after_a_failure() {
        let text = plist();
        assert!(text.contains(
            "<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>"
        ));
    }

    #[test]
    fn the_command_line_reads_back_as_written() {
        let args = program_arguments(&plist()).unwrap();
        assert_eq!(
            args,
            [
                "/Applications/periscope.app/Contents/MacOS/periscope-host",
                "--service-helper",
                "--name",
                "Tom & Jerry's <Mac>",
            ]
        );
    }

    #[test]
    fn a_file_without_a_command_line_reads_as_none() {
        assert_eq!(program_arguments("<plist><dict></dict></plist>"), None);
        assert_eq!(
            program_arguments("<key>ProgramArguments</key>\n<array>\n</array>"),
            None
        );
    }

    #[test]
    fn a_damaged_file_with_the_array_end_first_reads_as_none() {
        let text = "<key>ProgramArguments</key></array><string>x</string><array>";
        assert_eq!(program_arguments(text), None);
    }

    #[test]
    fn both_output_streams_go_to_the_log() {
        let text = plist();
        let log = "<string>/Library/Application Support/periscope/host.log</string>";
        assert_eq!(text.matches(log).count(), 2);
    }
}
