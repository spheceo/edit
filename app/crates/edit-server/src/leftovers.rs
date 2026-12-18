//! Dec 18: children survived an exec, and orphaned Claude turns could keep
//! calling the restarted server with the API token it had kept.

use std::collections::HashMap;

fn program(command: &str) -> &str {
    let executable = command.split_whitespace().next().unwrap_or("");
    executable.rsplit('/').next().unwrap_or("")
}

fn child_program(name: &str) -> bool {
    matches!(
        name,
        "claude" | "ffmpeg" | "edit-ffmpeg" | "ffprobe" | "edit-ffprobe" | "cloudflared"
    ) || name.strip_prefix("cloudflared-").is_some_and(|version| {
        !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    })
}

fn our_agent(command: &str, port: u16, token: &str) -> bool {
    let Some((_, config)) = command.split_once(" --mcp-config ") else {
        return false;
    };
    let mut values = serde_json::Deserializer::from_str(config).into_iter::<serde_json::Value>();
    let Some(Ok(config)) = values.next() else {
        return false;
    };
    let url = config
        .pointer("/mcpServers/edit/url")
        .and_then(serde_json::Value::as_str);
    let header = config
        .pointer("/mcpServers/edit/headers/X-Edit-Token")
        .and_then(serde_json::Value::as_str);
    url.is_some_and(|url| url.starts_with(&format!("http://127.0.0.1:{port}/mcp?")))
        && header == Some(token)
}

fn matching<'a>(
    list: &'a str,
    own: Option<u32>,
    identity: Option<(u16, &str)>,
) -> HashMap<u32, (u32, &'a str)> {
    let rows: HashMap<u32, (u32, &str)> = list
        .lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim_start().split_once(char::is_whitespace)?;
            let (parent, command) = rest.trim_start().split_once(char::is_whitespace)?;
            Some((
                pid.parse().ok()?,
                (parent.parse().ok()?, command.trim_start()),
            ))
        })
        .collect();
    rows.iter()
        .filter_map(|(&pid, &(parent, command))| {
            if pid <= 1 || Some(pid) == own {
                return None;
            }
            let name = program(command);
            let orphan = parent == 1
                || rows.get(&parent).is_some_and(|(_, command)| {
                    matches!(program(command), "systemd" | "launchd" | "init")
                });
            let matched = if Some(parent) == own {
                child_program(name)
            } else {
                name == "claude"
                    && orphan
                    && identity.is_some_and(|(port, token)| our_agent(command, port, token))
            };
            matched.then_some((pid, (parent, command)))
        })
        .collect()
}

fn processes() -> Option<String> {
    // The scan must finish inside the desktop quit budget.
    crate::process::output_of(
        &["/bin/ps", "-axww", "-o", "pid=,ppid=,command="],
        std::time::Duration::from_millis(250),
    )
}

/// Ends leftovers: this process's own children when `children` (it was re-run in place, or it is quitting), and
/// orphaned Claude turns still pointed at this server's port and token.
pub(crate) fn end(children: bool, identity: Option<(u16, &str)>) {
    if !children && identity.is_none() {
        return;
    }
    let own = children.then(std::process::id);
    let Some(first) = processes() else { return };
    let candidates = matching(&first, own, identity);
    if candidates.is_empty() {
        return;
    }
    // Confirm each PID still has the same parent and command before signalling.
    let Some(current) = processes() else { return };
    let checked = matching(&current, own, identity);
    for (pid, process) in candidates {
        if checked.get(&pid) == Some(&process) {
            // SAFETY: positive PID, matched and rechecked above.
            if unsafe { libc::kill(pid as libc::pid_t, libc::SIGTERM) } == 0 {
                crate::diag::info(
                    "server",
                    &format!("ended leftover {} ({pid})", program(process.1)),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::matching;

    #[test]
    fn leftovers_only_match_own_children_and_orphans_for_this_port_and_home() {
        let agent = |port, token| {
            format!(
                r#"/opt/bin/claude --mcp-config {{"mcpServers":{{"edit":{{"url":"http://127.0.0.1:{port}/mcp?project=one&by=edit","headers":{{"X-Edit-Token":"{token}"}}}}}}}} --strict-mcp-config"#
            )
        };
        let list = format!(
            "1 0 /sbin/init\n22 1 /bin/edit\n23 22 /usr/bin/ffmpeg -i in\n24 22 cloudflared-1.2\n25 22 cat /opt/ffprobe\n26 22 edit-ffprobe\n27 1 {}\n28 1 {}\n29 1 {}\n30 35 {}\n31 32 {}\n32 1 /usr/lib/systemd/systemd --user\n33 22 claude\n34 1 /usr/bin/ffmpeg\n35 1 /bin/edit\n36 1 cat {}\n37 1 claude --mcp-config {{}}",
            agent(7700, "ours"), agent(7701, "ours"), agent(7700, "other"),
            agent(7700, "ours"), agent(7700, "ours"), agent(7700, "ours"),
        );
        let pids = |identity| {
            let mut pids: Vec<_> = matching(&list, Some(22), identity).into_keys().collect();
            pids.sort_unstable();
            pids
        };
        assert_eq!(pids(Some((7700, "ours"))), [23, 24, 26, 27, 31, 33]);
        assert_eq!(pids(None), [23, 24, 26, 33]);
        let mut orphans: Vec<_> = matching(&list, None, Some((7700, "ours")))
            .into_keys()
            .collect();
        orphans.sort_unstable();
        assert_eq!(orphans, [27, 31]);
    }
}
