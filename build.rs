use std::{env, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rustc-link-arg=-Tlinkall.x");
    println!("cargo:rerun-if-env-changed=GEEKMAGIC_ENV_FILE");

    let file = env::var_os("GEEKMAGIC_ENV_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(".env"));
    println!("cargo:rerun-if-changed={}", file.display());
    if !file.exists() {
        assert!(
            env::var_os("GEEKMAGIC_ENV_FILE").is_none(),
            "configuration file not found"
        );
        return;
    }

    // Load the settings here so Cargo only passes them to our own Rust crate.
    let output = Command::new("sh")
        .args([
            "-c",
            r#". "$1"; printf '%s\000' "${WIFI_SSID:?}" "${WIFI_PASS?}" "${DEVICE_TOKEN:?}" "${WIFI_SSID_2-}" "${WIFI_PASS_2-}""#,
            "geekmagic-config",
        ])
        .arg(
            file.canonicalize()
                .expect("resolve device configuration file"),
        )
        .output()
        .expect("read device configuration");
    assert!(output.status.success(), "invalid device configuration");
    let fields: Vec<_> = output.stdout.split(|&b| b == 0).collect();
    assert_eq!(fields.len(), 6, "invalid device configuration fields");
    let names = [
        "WIFI_SSID",
        "WIFI_PASS",
        "DEVICE_TOKEN",
        "WIFI_SSID_2",
        "WIFI_PASS_2",
    ];
    for (name, bytes) in names.into_iter().zip(fields) {
        let value = std::str::from_utf8(bytes).expect("device configuration must be UTF-8");
        assert!(
            !value.contains(['\r', '\n']),
            "device configuration must fit on one line"
        );
        println!("cargo:rustc-env={name}={value}");
    }
}
