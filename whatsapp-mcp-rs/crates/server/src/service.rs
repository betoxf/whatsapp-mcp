//! Runs the WhatsApp connection as a service of its own, so no MCP client
//! holds it: launchd starts it at login and again if it stops, and every
//! client (each Claude session, any other app) passes its calls to it through
//! the relay (see relay.rs).
//!
//!     whatsapp-mcp service install     start it now and at every login
//!     whatsapp-mcp service status      is it running and answering
//!     whatsapp-mcp service restart     after linking again, say
//!     whatsapp-mcp service stop|start  pause it, start it again
//!     whatsapp-mcp service uninstall   back to the first copy holding it
//!     whatsapp-mcp service run         what launchd runs
//!
//! `install` leaves `service.json` in the store. While it is there, the copies
//! started by MCP clients never take the connection themselves, even while the
//! service is restarting, so it stays with the service.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// Left in the store while the service is installed
pub const MARKER: &str = "service.json";

pub fn installed(store_dir: &Path) -> bool {
    store_dir.join(MARKER).is_file()
}

/// The launchd label; WHATSAPP_SERVICE_LABEL gives a test service its own
pub fn label() -> String {
    std::env::var("WHATSAPP_SERVICE_LABEL").unwrap_or_else(|_| "io.github.betoxf.whatsapp-mcp".into())
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The launchd job: the program in service mode on this store, kept alive.
/// launchd gives a bare PATH; ffmpeg (voice notes) is usually in Homebrew's.
pub fn plist(label: &str, exe: &Path, store_dir: &Path, env: &[(String, String)]) -> String {
    let mut vars = String::from(
        "\t\t<key>PATH</key>\n\t\t<string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>\n",
    );
    for (k, v) in env {
        vars.push_str(&format!("\t\t<key>{}</key>\n\t\t<string>{}</string>\n", xml(k), xml(v)));
    }
    let args = [exe.to_string_lossy().to_string(), "service".into(), "run".into(), "--store".into(), store_dir.to_string_lossy().to_string()];
    let args: String = args.iter().map(|a| format!("\t\t<string>{}</string>\n", xml(a))).collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>Label</key>
	<string>{label}</string>
	<key>ProgramArguments</key>
	<array>
{args}	</array>
	<key>EnvironmentVariables</key>
	<dict>
{vars}	</dict>
	<key>RunAtLoad</key>
	<true/>
	<key>KeepAlive</key>
	<true/>
	<key>ThrottleInterval</key>
	<integer>10</integer>
	<key>StandardOutPath</key>
	<string>/dev/null</string>
	<key>StandardErrorPath</key>
	<string>{err}</string>
</dict>
</plist>
"#,
        label = xml(label),
        err = xml(&store_dir.join("service.err").to_string_lossy()),
    )
}

/// The settings to keep: WHATSAPP_* variables set when installing, except the
/// ones that say where the store is (the job names it) or name the service
fn settings_to_keep() -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = std::env::vars()
        .filter(|(k, _)| k.starts_with("WHATSAPP_"))
        .filter(|(k, _)| !matches!(k.as_str(), "WHATSAPP_STORE_DIR" | "WHATSAPP_SERVICE_LABEL"))
        .collect();
    env.sort();
    env
}

pub fn command(store_dir: &Path, what: Option<&str>) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        macos::command(store_dir, what)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (store_dir, what, settings_to_keep());
        bail!(
            "`whatsapp-mcp service` installs itself only on macOS for now. Elsewhere, have your system's service \
             manager run `whatsapp-mcp service run` and keep it running."
        )
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use std::process::Command;

    fn uid() -> Result<String> {
        let out = Command::new("/usr/bin/id").arg("-u").output().context("could not run id -u")?;
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }

    fn plist_path(label: &str) -> Result<PathBuf> {
        let home = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(PathBuf::from(home).join("Library/LaunchAgents").join(format!("{label}.plist")))
    }

    fn launchctl(args: &[&str]) -> Result<(bool, String)> {
        let out = Command::new("/bin/launchctl").args(args).output().context("could not run launchctl")?;
        let text = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        Ok((out.status.success(), text))
    }

    fn start(label: &str, plist: &Path) -> Result<()> {
        let domain = format!("gui/{}", uid()?);
        // Loaded already: unload first, so the job reads the file again
        let _ = launchctl(&["bootout", &format!("{domain}/{label}")]);
        let (ok, text) = launchctl(&["bootstrap", &domain, &plist.to_string_lossy()])?;
        if !ok {
            bail!("launchctl bootstrap failed: {}", text.trim());
        }
        Ok(())
    }

    fn stop(label: &str) -> Result<()> {
        let (ok, text) = launchctl(&["bootout", &format!("gui/{}/{label}", uid()?)])?;
        if !ok && !text.contains("No such process") && !text.contains("Could not find") {
            bail!("launchctl bootout failed: {}", text.trim());
        }
        Ok(())
    }

    /// (running, pid) as launchd reports the job
    fn state(label: &str) -> Result<Option<(String, Option<u32>)>> {
        let (ok, text) = launchctl(&["print", &format!("gui/{}/{label}", uid()?)])?;
        if !ok {
            return Ok(None);
        }
        let field = |name: &str| {
            text.lines().map(str::trim).find_map(|l| l.strip_prefix(name).map(|v| v.trim().to_string()))
        };
        let state = field("state = ").unwrap_or_else(|| "unknown".into());
        let pid = field("pid = ").and_then(|p| p.parse().ok());
        Ok(Some((state, pid)))
    }

    pub fn command(store_dir: &Path, what: Option<&str>) -> Result<()> {
        let label = label();
        let plist = plist_path(&label)?;
        match what {
            Some("install") => {
                let exe = std::env::current_exe()?;
                let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
                std::fs::create_dir_all(store_dir)?;
                let store_dir = std::fs::canonicalize(store_dir)?;
                std::fs::create_dir_all(plist.parent().unwrap())?;
                std::fs::write(&plist, super::plist(&label, &exe, &store_dir, &settings_to_keep()))?;
                std::fs::write(
                    store_dir.join(MARKER),
                    serde_json::to_vec(&serde_json::json!({"label": label, "plist": plist}))?,
                )?;
                start(&label, &plist)?;
                eprintln!(
                    "Installed. The service holds the WhatsApp connection from now on, starts at every login and again \
                     if it stops. The copies your apps start pass their calls to it.\n\
                     A copy that already holds the connection keeps it until it ends; restart that app or session."
                );
                eprintln!("Job: {}", plist.display());
            }
            Some("uninstall") => {
                stop(&label)?;
                let _ = std::fs::remove_file(&plist);
                let _ = std::fs::remove_file(store_dir.join(MARKER));
                eprintln!("Uninstalled. The first copy an app starts holds the connection again.");
            }
            Some("start") => {
                if !plist.is_file() {
                    bail!("the service is not installed: run `whatsapp-mcp service install`");
                }
                start(&label, &plist)?;
                eprintln!("Started.");
            }
            Some("stop") => {
                stop(&label)?;
                eprintln!(
                    "Stopped until the next login or `whatsapp-mcp service start`. Your apps' copies still leave the \
                     connection to the service, so WhatsApp calls that need it fail until then."
                );
            }
            Some("restart") => {
                let (ok, text) = launchctl(&["kickstart", "-k", &format!("gui/{}/{label}", uid()?)])?;
                if !ok {
                    bail!("launchctl kickstart failed: {}", text.trim());
                }
                eprintln!("Restarted.");
            }
            Some("status") | None => {
                let marker = if installed(store_dir) { "installed" } else { "not installed" };
                match state(&label)? {
                    None => eprintln!("Service {marker}; launchd has no job {label}."),
                    Some((state, pid)) => {
                        let pid = pid.map(|p| format!(", pid {p}")).unwrap_or_default();
                        eprintln!("Service {marker}; launchd job {label}: {state}{pid}.");
                    }
                }
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                let answers = rt.block_on(crate::relay::holder_answers(store_dir));
                eprintln!(
                    "{}",
                    if answers { "A copy holding the connection answers." } else { "No copy holding the connection answers." }
                );
            }
            Some(other) => bail!("unknown: service {other} (install, status, restart, stop, start, uninstall)"),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_runs_this_program_on_this_store_and_keeps_it_alive() {
        let p = plist(
            "test.label",
            Path::new("/opt/wa & co/whatsapp-mcp"),
            Path::new("/tmp/store"),
            &[("WHATSAPP_READ_ONLY".into(), "1".into())],
        );
        assert!(p.contains("<string>/opt/wa &amp; co/whatsapp-mcp</string>\n\t\t<string>service</string>\n\t\t<string>run</string>"));
        assert!(p.contains("<string>--store</string>\n\t\t<string>/tmp/store</string>"));
        assert!(p.contains("<key>KeepAlive</key>\n\t<true/>"));
        assert!(p.contains("<key>WHATSAPP_READ_ONLY</key>\n\t\t<string>1</string>"));
        assert!(p.contains("/opt/homebrew/bin"));
    }

    #[test]
    fn the_marker_says_installed() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!installed(dir.path()));
        std::fs::write(dir.path().join(MARKER), "{}").unwrap();
        assert!(installed(dir.path()));
    }
}
