//! The host's checks that run on this machine (`belay.deploy.checks`), before a trial is confirmed.

use std::time::Instant;

use crate::child::{self, Limits, Stderr};
use crate::inventory::Host;
use crate::programs::Programs;
use crate::ui::plain_text;

/// How much of what a failed check printed the report shows.
const LAST_LINES: usize = 5;

/// Runs the checks in name order, stopping one that still runs `until` then. `Err` names the first that
/// failed, with the end of what it printed. `starts` is called before each.
pub fn check(
    host: &Host,
    address: &str,
    programs: &Programs,
    until: Instant,
    starts: impl Fn(&str),
) -> Result<(), String> {
    for (name, check) in &host.deploy.checks {
        let argv: Vec<String> = check
            .command
            .iter()
            .map(|word| expand_placeholders(word, &host.name, address))
            .collect();
        let Some((program, arguments)) = argv.split_first() else {
            return Err(format!("check {name} from here has an empty command"));
        };
        starts(name);
        let mut command = programs.command(program);
        command.args(arguments);
        let limits = Limits {
            until: Some(until),
            ..Limits::default()
        };
        let output = child::capture_within(command, program, None, Stderr::Capture, limits)
            .map_err(|error| format!("check {name} from here: {error}"))?;
        if !output.success() {
            let printed = plain_text(&format!("{}{}", output.stdout, output.stderr));
            let lines: Vec<&str> = printed.lines().filter(|line| !line.is_empty()).collect();
            let mut why = format!("check {name} from here failed ({})", output.status());
            for line in &lines[lines.len().saturating_sub(LAST_LINES)..] {
                why.push_str(&format!("\n  {line}"));
            }
            return Err(why);
        }
    }
    Ok(())
}

/// Expands `{host}` and `{address}` in one pass so a host name containing `{address}` is not
/// substituted twice.
fn expand_placeholders(template: &str, host: &str, address: &str) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(brace) = rest.find('{') {
        out.push_str(&rest[..brace]);
        rest = &rest[brace..];
        if let Some(after) = rest.strip_prefix("{host}") {
            out.push_str(host);
            rest = after;
        } else if let Some(after) = rest.strip_prefix("{address}") {
            out.push_str(address);
            rest = after;
        } else {
            out.push('{');
            rest = &rest[1..];
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::expand_placeholders;

    #[test]
    fn placeholders_expand_in_a_single_pass() {
        assert_eq!(
            expand_placeholders("https://{address}/{host}", "web-1", "10.0.0.1"),
            "https://10.0.0.1/web-1"
        );
        assert_eq!(
            expand_placeholders("{host}@{address}", "{address}", "10.0.0.1"),
            "{address}@10.0.0.1"
        );
    }
}
