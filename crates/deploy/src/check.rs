//! `belay check`: runs every declared health check (required and optional) once, on this machine
//! (without SSH or a flake) or on selected remote hosts.

use std::path::Path;
use std::process::{Command, Stdio};

use belay_protocol::{CheckReport, CheckStatus, Report, exit};
use serde_json::json;

use crate::cli::Global;
use crate::engine;
use crate::error::{Error, Result};
use crate::interrupt;
use crate::inventory::{self, Host, Selection};
use crate::reach::{self, ENGINE};
use crate::session::Session;
use crate::setup::OnDemand;
use crate::ssh::Connection;
use crate::sudo::{self, Login};
use crate::ui::{self, Palette};

/// `belay check` on this machine: runs `/run/current-system/bin/belay-host check --json`, using
/// sudo when not root. Needs no flake and no `belaySettings`.
pub fn local(global: &Global) -> Result<i32> {
    if !Path::new(ENGINE).exists() {
        return Err(Error::refused(
            "this machine is not on belay (`belay.enable` is off)",
        ));
    }
    let is_root = nix::unistd::geteuid().is_root();
    let mut command = if is_root {
        Command::new(ENGINE)
    } else {
        let mut sudo = Command::new("sudo");
        if global.non_interactive {
            sudo.arg("--non-interactive");
        }
        sudo.arg("--").arg(ENGINE);
        sudo
    };
    let label = if is_root { "belay-host" } else { "sudo" };
    let output = command
        .args(["check", "--json"])
        .stdout(Stdio::piped())
        .spawn()
        .and_then(|child| child.wait_with_output())
        .map_err(|source| Error::refused(format!("cannot run `{label}`")).with_source(source))?;
    let code = output.status.code().unwrap_or(exit::NEEDS_HUMAN);
    let report = Report::last_in(&String::from_utf8_lossy(&output.stdout));
    let Some(report) = report else {
        if !is_root && code == exit::FAILED {
            return Err(Error::refused("sudo did not run `belay-host check`"));
        }
        return Err(Error::new(
            code,
            format!(
                "checking this machine gave no report: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    };
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "localhost".to_string());
    if global.json {
        ui::println_out(&host_check_json(&host, code, &report));
    } else {
        let palette = Palette::stdout(global.color);
        ui::print_out(&render_host_checks(&host, &report, palette));
    }
    Ok(code)
}

/// `belay check SEL…|--all`: runs `/run/current-system/bin/belay-host check --json` on each
/// selected host in wave order.
pub fn remote(global: &Global, selection: &Selection) -> Result<i32> {
    let hosts: Vec<Host> =
        inventory::in_wave_order(inventory::selected(&global.source, selection)?);
    inventory::check_protocols(&global.source, &hosts)?;
    let mut contacts = Vec::new();
    for host in &hosts {
        interrupt::check()?;
        let (target, probe) = reach::contact(host, None)?;
        if probe.engine.is_none() {
            return Err(Error::refused(format!(
                "{} is not on belay yet: its running system has no engine",
                host.name
            )));
        }
        contacts.push((target, probe.uid == 0));
    }
    let session = Session::default();
    for (host, (target, _)) in hosts.iter().zip(&contacts) {
        session.reached(&host.name, target.clone());
    }
    let logins: Vec<Login> = hosts
        .iter()
        .zip(&contacts)
        .map(|(host, (target, root))| Login {
            name: &host.name,
            target,
            root: *root,
        })
        .collect();
    let on_demand = OnDemand::new(&global.source);
    let setup = on_demand.get(logins.iter().any(|login| !login.root))?;
    let credentials = sudo::collect(
        &logins,
        setup.settings.sudo.password_command.as_deref(),
        &setup.programs,
        !global.non_interactive,
    )?;
    session.set_credentials(credentials);

    let palette = Palette::stdout(global.color);
    let mut codes = Vec::new();
    for (index, host) in hosts.iter().enumerate() {
        interrupt::check()?;
        let answer = engine::call(
            &session,
            &host.name,
            Connection::Fresh,
            engine::CURRENT,
            &["check"],
            true,
        )?;
        let code = answer.code().unwrap_or(exit::NEEDS_HUMAN);
        let Some(report) = answer.report else {
            codes.push(exit::NEEDS_HUMAN);
            eprintln!(
                "belay: {}: check gave no report ({})",
                host.name,
                answer.why()
            );
            continue;
        };
        codes.push(code);
        if global.json {
            ui::println_out(&host_check_json(&host.name, code, &report));
        } else {
            if index > 0 {
                ui::println_out("");
            }
            ui::print_out(&render_host_checks(&host.name, &report, palette));
        }
    }
    Ok(worst_exit(&codes))
}

fn worst_exit(codes: &[i32]) -> i32 {
    if let Some(known) = [
        exit::NEEDS_HUMAN,
        exit::FAILED,
        exit::PENDING,
        exit::REFUSED,
    ]
    .into_iter()
    .find(|code| codes.contains(code))
    {
        return known;
    }
    if codes.iter().any(|&code| code != exit::OK) {
        exit::FAILED
    } else {
        exit::OK
    }
}

pub fn host_check_json(host: &str, code: i32, report: &Report) -> String {
    json!({
        "type": "check",
        "host": host,
        "exit": code,
        "checks": report.checks,
        "refusal": report.refusal,
    })
    .to_string()
}

pub fn render_host_checks(host: &str, report: &Report, palette: Palette) -> String {
    if let Some(refusal) = &report.refusal {
        return format!(
            "{}: {} ({})\n",
            palette.bold(host),
            palette.warn("busy"),
            refusal.output.trim()
        );
    }
    let checks = report.checks.as_deref().unwrap_or_default();
    if checks.is_empty() {
        return format!(
            "{}: {}\n",
            palette.bold(host),
            palette.dim("no health checks declared")
        );
    }
    let passed = checks
        .iter()
        .filter(|check| check.state == CheckStatus::Passed)
        .count();
    let summary = format!("{passed}/{} passed", checks.len());
    let summary_styled = if passed == checks.len() {
        palette.ok(&summary)
    } else if checks.iter().any(|c| c.state == CheckStatus::Failed) {
        palette.err(&summary)
    } else {
        palette.warn(&summary)
    };
    let rows: Vec<Vec<String>> = checks
        .iter()
        .map(|check| check_row(check, palette))
        .collect();
    let mut out = format!("{}  ({})\n", palette.bold(host), summary_styled);
    out.push_str(&ui::table(
        palette,
        &["check", "state", "unit", "details"],
        &rows,
    ));
    out
}

fn check_row(check: &CheckReport, palette: Palette) -> Vec<String> {
    let state = match check.state {
        CheckStatus::Passed => {
            if palette.styled {
                format!("{} {}", palette.check_mark(), palette.ok("passed"))
            } else {
                "passed".to_string()
            }
        }
        CheckStatus::Pending => {
            if palette.styled {
                format!("{} {}", palette.warn_mark(), palette.warn("pending"))
            } else {
                "pending".to_string()
            }
        }
        CheckStatus::Failed => {
            if palette.styled {
                format!("{} {}", palette.cross_mark(), palette.err("failed"))
            } else {
                "failed".to_string()
            }
        }
        CheckStatus::Unknown => "unknown".to_string(),
    };
    let details = check
        .message
        .as_deref()
        .map(|msg| msg.lines().next().unwrap_or(msg).trim().to_string())
        .unwrap_or_default();
    vec![
        palette.bold(&check.name),
        state,
        palette.dim(&check.unit),
        details,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use belay_protocol::ResultKind;

    fn report_with(checks: Vec<CheckReport>) -> Report {
        Report {
            protocol: 1,
            engine: "0.1.0".into(),
            result: ResultKind::Ok,
            boot_id: "b".into(),
            running: "/nix/store/r".into(),
            booted: "/nix/store/r".into(),
            boot_default: Some("/nix/store/r".into()),
            trial: None,
            boot: None,
            boot_check: None,
            checks: Some(checks),
            failed_units: vec![],
            restart: None,
            refusal: None,
        }
    }

    #[test]
    fn renders_host_checks_in_plain_and_styled_modes() {
        let report = report_with(vec![
            CheckReport {
                name: "web".into(),
                unit: "nginx.service".into(),
                state: CheckStatus::Passed,
                message: None,
            },
            CheckReport {
                name: "api".into(),
                unit: "belay-check-api.service".into(),
                state: CheckStatus::Pending,
                message: Some("curl: 503".into()),
            },
        ]);
        let plain = render_host_checks("web-1", &report, Palette::plain());
        assert!(plain.contains("web-1  (1/2 passed)"), "{plain}");
        assert!(plain.contains("nginx.service"), "{plain}");
        assert!(plain.contains("curl: 503"), "{plain}");
        assert!(!plain.contains('\x1b'));

        let styled = render_host_checks("web-1", &report, Palette::styled());
        assert!(styled.contains('\x1b'));
        assert!(styled.contains("1/2 passed"));
    }

    #[test]
    fn worst_exit_picks_most_urgent_status() {
        assert_eq!(worst_exit(&[0, 0]), 0);
        assert_eq!(worst_exit(&[0, 3]), 3);
        assert_eq!(worst_exit(&[0, 75, 3]), 75);
        assert_eq!(worst_exit(&[0, 75, 4]), 4);
        assert_eq!(worst_exit(&[255]), exit::FAILED);
        assert_eq!(worst_exit(&[0, 2]), exit::FAILED);
    }
}
