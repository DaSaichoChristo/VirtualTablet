//! Minimal ADB integration: device discovery, reverse tunnels and app launch.

use anyhow::{bail, Context, Result};
use std::process::Command;

pub const APP_PACKAGE: &str = "dev.virtualtablet";
pub const APP_COMPONENT: &str = "dev.virtualtablet/.MainActivity";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub state: String,
    pub model: Option<String>,
    pub product: Option<String>,
    pub device: Option<String>,
    pub transport_id: Option<String>,
}

/// Parse the output of `adb devices -l`.
pub fn parse_devices(output: &str) -> Vec<AdbDevice> {
    let mut devices = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('*') || line.starts_with("List of devices") {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let state = parts[1].to_string();
        // Known adb states; this also filters daemon/status noise robustly.
        if !matches!(
            state.as_str(),
            "device" | "offline" | "unauthorized" | "recovery" | "sideload" | "bootloader"
        ) {
            continue;
        }
        let mut model = None;
        let mut product = None;
        let mut device = None;
        let mut transport_id = None;
        for field in &parts[2..] {
            if let Some((key, value)) = field.split_once(':') {
                match key {
                    "model" => model = Some(value.to_string()),
                    "product" => product = Some(value.to_string()),
                    "device" => device = Some(value.to_string()),
                    "transport_id" => transport_id = Some(value.to_string()),
                    _ => {}
                }
            }
        }
        devices.push(AdbDevice {
            serial: parts[0].to_string(),
            state,
            model,
            product,
            device,
            transport_id,
        });
    }
    devices
}

pub fn list_devices(adb_bin: &str) -> Result<Vec<AdbDevice>> {
    let output = Command::new(adb_bin)
        .args(["devices", "-l"])
        .output()
        .with_context(|| format!("failed to run `{adb_bin}`; is android-tools installed?"))?;
    if !output.status.success() {
        bail!(
            "`{adb_bin} devices -l` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(parse_devices(&String::from_utf8_lossy(&output.stdout)))
}

pub fn select_device<'a>(
    devices: &'a [AdbDevice],
    requested_serial: Option<&str>,
) -> Result<&'a AdbDevice> {
    if let Some(serial) = requested_serial {
        let Some(device) = devices.iter().find(|d| d.serial == serial) else {
            bail!("ADB device `{serial}` not found. Run `adb devices -l` and check the serial.");
        };
        ensure_ready(device)?;
        return Ok(device);
    }

    let ready: Vec<&AdbDevice> = devices.iter().filter(|d| d.state == "device").collect();
    match ready.len() {
        1 => Ok(ready[0]),
        0 => {
            if let Some(unauthorized) = devices.iter().find(|d| d.state == "unauthorized") {
                bail!(
                    "ADB device {} is unauthorized. Unlock the tablet, accept the \"Allow USB debugging?\" dialog, and retry.",
                    unauthorized.serial
                );
            }
            let offline: Vec<&str> = devices
                .iter()
                .filter(|d| d.state != "device")
                .map(|d| d.serial.as_str())
                .collect();
            if !offline.is_empty() {
                bail!(
                    "ADB sees device(s) in a non-ready state: {}. Reconnect the USB cable, check USB debugging, and retry.",
                    offline.join(", ")
                );
            }
            bail!(
                "No ADB device found. Connect the tablet with a data-capable USB cable, unlock it, and authorize USB debugging."
            );
        }
        _ => {
            let list = ready
                .iter()
                .map(|d| {
                    format!(
                        "{} ({})",
                        d.serial,
                        d.model.as_deref().unwrap_or("unknown model")
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            bail!("Multiple ADB devices are ready: {list}. Choose one with --device <serial>.");
        }
    }
}

fn ensure_ready(device: &AdbDevice) -> Result<()> {
    match device.state.as_str() {
        "device" => Ok(()),
        "unauthorized" => bail!(
            "ADB device {} is unauthorized. Unlock the tablet, accept the \"Allow USB debugging?\" dialog, and retry.",
            device.serial
        ),
        other => bail!(
            "ADB device {} is in state `{other}` instead of `device`. Reconnect it and retry.",
            device.serial
        ),
    }
}

fn run_adb(adb_bin: &str, serial: &str, args: &[&str]) -> Result<std::process::Output> {
    Command::new(adb_bin)
        .arg("-s")
        .arg(serial)
        .args(args)
        .output()
        .with_context(|| format!("failed to run `{adb_bin}`"))
}

/// Parse the remote endpoints (`tcp:PORT`) listed by `adb reverse --list`.
pub fn parse_reverse_list(output: &str) -> Vec<String> {
    let mut remotes = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('*') {
            continue;
        }
        // Lines look like `<serial> tcp:REMOTE tcp:LOCAL`; the remote comes first.
        let mut endpoints = line.split_whitespace().filter(|t| t.starts_with("tcp:"));
        if let Some(remote) = endpoints.next() {
            remotes.push(remote.to_string());
        }
    }
    remotes
}

pub fn list_reverse(adb_bin: &str, serial: &str) -> Result<Vec<String>> {
    let output = run_adb(adb_bin, serial, &["reverse", "--list"])?;
    if !output.status.success() {
        bail!(
            "`adb -s {serial} reverse --list` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(parse_reverse_list(&String::from_utf8_lossy(&output.stdout)))
}

pub fn add_reverse(adb_bin: &str, serial: &str, port: u16) -> Result<()> {
    let mapping = format!("tcp:{port}");
    // Never remove an existing mapping: it may belong to another tool/run.
    if list_reverse(adb_bin, serial)?.contains(&mapping) {
        bail!(
            "adb reverse {mapping} is already in use on device {serial}; refusing to remove an existing mapping. Use another port or remove that mapping manually."
        );
    }
    let output = run_adb(adb_bin, serial, &["reverse", &mapping, &mapping])?;
    if !output.status.success() {
        bail!(
            "`adb reverse {mapping} {mapping}` failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

pub fn remove_reverse(adb_bin: &str, serial: &str, port: u16) -> Result<()> {
    let mapping = format!("tcp:{port}");
    // Remove only the exact mapping recorded in our state; never `--remove-all`.
    let output = run_adb(adb_bin, serial, &["reverse", "--remove", &mapping])?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        // Missing mapping is already the desired idempotent end state.
        if detail.to_ascii_lowercase().contains("not found")
            || detail.to_ascii_lowercase().contains("no such")
        {
            return Ok(());
        }
        bail!(
            "`adb -s {serial} reverse --remove {mapping}` failed: {}",
            detail.trim()
        );
    }
    Ok(())
}

/// Force-stop the tablet app so it exits even if it does not close itself.
/// This only targets the app package and never touches reverse mappings.
pub fn force_stop(adb_bin: &str, serial: &str) -> Result<()> {
    let stop = run_adb(adb_bin, serial, &["shell", "am", "force-stop", APP_PACKAGE])?;
    if !stop.status.success() {
        bail!(
            "failed to stop the tablet app: {}",
            String::from_utf8_lossy(&stop.stderr).trim()
        );
    }
    Ok(())
}

fn show_stats_text(show_stats: bool) -> &'static str {
    if show_stats {
        "true"
    } else {
        "false"
    }
}

/// Arguments passed to `adb -s <serial> ...` for launching the tablet app.
pub fn launch_args(port: u16, token: &str, show_stats: bool) -> Vec<String> {
    vec![
        "shell".to_string(),
        "am".to_string(),
        "start".to_string(),
        "-n".to_string(),
        APP_COMPONENT.to_string(),
        "--ei".to_string(),
        "port".to_string(),
        port.to_string(),
        "--es".to_string(),
        "token".to_string(),
        token.to_string(),
        "--ez".to_string(),
        "show_stats".to_string(),
        show_stats_text(show_stats).to_string(),
    ]
}

pub fn launch_app(
    adb_bin: &str,
    serial: &str,
    port: u16,
    token: &str,
    show_stats: bool,
) -> Result<()> {
    // Always start from a clean app process so a new port/token is picked up.
    force_stop(adb_bin, serial)?;

    let args = launch_args(port, token, show_stats);
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = run_adb(adb_bin, serial, &arg_refs)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() || stdout.contains("Error") || stderr.contains("Error") {
        bail!(
            "could not launch {APP_COMPONENT} on the tablet. Is the APK installed?\n  stdout: {}\n  stderr: {}",
            stdout.trim(),
            stderr.trim()
        );
    }
    Ok(())
}

pub fn manual_launch_command(serial: &str, port: u16, token: &str, show_stats: bool) -> String {
    format!(
        "adb -s {serial} shell am force-stop {APP_PACKAGE} && adb -s {serial} shell am start -n {APP_COMPONENT} --ei port {port} --es token {token} --ez show_stats {}",
        show_stats_text(show_stats)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
* daemon not running; starting now at tcp:5037
* daemon started successfully
List of devices attached
XCD1101AC825403908     device usb:1-2 product:MagicNotePad_NOEEA model:MNP1095 device:MagicNotePad transport_id:3
R58M123456A            unauthorized usb:1-3 transport_id:4
emulator-5554          offline transport_id:5
";

    #[test]
    fn parses_adb_devices_long_output() {
        let devices = parse_devices(SAMPLE);
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[0].serial, "XCD1101AC825403908");
        assert_eq!(devices[0].state, "device");
        assert_eq!(devices[0].model.as_deref(), Some("MNP1095"));
        assert_eq!(devices[0].product.as_deref(), Some("MagicNotePad_NOEEA"));
        assert_eq!(devices[0].device.as_deref(), Some("MagicNotePad"));
        assert_eq!(devices[0].transport_id.as_deref(), Some("3"));
        assert_eq!(devices[1].state, "unauthorized");
        assert_eq!(devices[2].state, "offline");
    }

    #[test]
    fn parses_reverse_list_endpoints() {
        let output = "\
XCD1101AC825403908 tcp:27100 tcp:27100
XCD1101AC825403908 tcp:41234 tcp:41234
";
        assert_eq!(
            parse_reverse_list(output),
            vec!["tcp:27100".to_string(), "tcp:41234".to_string()]
        );
        assert_eq!(
            parse_reverse_list("\ntcp:8080 tcp:8080\n"),
            vec!["tcp:8080".to_string()]
        );
        assert!(parse_reverse_list("").is_empty());
    }

    #[test]
    fn selects_the_only_ready_device() {
        let devices = parse_devices(SAMPLE);
        let selected = select_device(&devices, None).unwrap();
        assert_eq!(selected.serial, "XCD1101AC825403908");
    }

    #[test]
    fn selects_requested_serial() {
        let devices = parse_devices(SAMPLE);
        let selected = select_device(&devices, Some("XCD1101AC825403908")).unwrap();
        assert_eq!(selected.model.as_deref(), Some("MNP1095"));
    }

    #[test]
    fn rejects_requested_unauthorized_device_with_guidance() {
        let devices = parse_devices(SAMPLE);
        let error = select_device(&devices, Some("R58M123456A")).unwrap_err();
        assert!(error.to_string().contains("unauthorized"));
        assert!(error.to_string().contains("Allow USB debugging"));
    }

    #[test]
    fn unauthorized_only_explains_authorization() {
        let devices = parse_devices(SAMPLE);
        let error = select_device(&devices[1..2], None).unwrap_err();
        assert!(error.to_string().contains("unauthorized"));
    }

    #[test]
    fn no_devices_explains_setup() {
        let devices = parse_devices("List of devices attached\n\n");
        let error = select_device(&devices, None).unwrap_err();
        assert!(error.to_string().contains("No ADB device found"));
        assert!(error.to_string().contains("USB debugging"));
    }

    #[test]
    fn manual_launch_command_is_a_complete_no_launch_recovery_command() {
        let command = manual_launch_command("SERIAL", 41234, "abc123", true);
        assert!(command.contains("adb -s SERIAL shell am force-stop dev.virtualtablet"));
        assert!(command.contains("adb -s SERIAL shell am start -n dev.virtualtablet/.MainActivity"));
        assert!(command.contains("--ei port 41234"));
        assert!(command.contains("--es token abc123"));
        assert!(command.contains("--ez show_stats true"));

        let command = manual_launch_command("SERIAL", 41234, "abc123", false);
        assert!(command.contains("--ez show_stats false"));
        assert!(!command.contains("--ez show_stats true"));
    }

    #[test]
    fn launch_args_encode_show_stats_boolean() {
        for show_stats in [false, true] {
            let args = launch_args(41234, "abc123", show_stats);
            let expected = if show_stats { "true" } else { "false" };
            let flag = args
                .iter()
                .position(|arg| arg == "--ez")
                .expect("--ez present");
            assert_eq!(args.get(flag + 1).map(String::as_str), Some("show_stats"));
            assert_eq!(args.get(flag + 2).map(String::as_str), Some(expected));
            assert!(
                args.windows(3)
                    .any(|window| window == ["--ez", "show_stats", expected]),
                "args: {args:?}"
            );
        }
    }

    #[test]
    fn multiple_ready_devices_require_selection() {
        let output = "\
List of devices attached
AAA device model:One transport_id:1
BBB device model:Two transport_id:2
";
        let devices = parse_devices(output);
        let error = select_device(&devices, None).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("AAA"));
        assert!(message.contains("BBB"));
        assert!(message.contains("--device"));
    }
}
