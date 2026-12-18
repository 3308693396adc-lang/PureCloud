fn main() {
    println!("cargo:rerun-if-env-changed=PURECLOUD_PUBLIC_REPO");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    println!("cargo:rustc-check-cfg=cfg(bundled_tsbridge)");
    println!("cargo:rerun-if-env-changed=PURECLOUD_PREBUILT_TSBRIDGE");
    if matches!(target_os.as_str(), "windows" | "linux")
        && std::env::var("PROFILE").as_deref() == Ok("release")
    {
        let bin_name = if target_os == "windows" {
            "tsbridge.exe"
        } else {
            "tsbridge"
        };
        let goarch = match target_arch.as_str() {
            "aarch64" => "arm64",
            _ => "amd64",
        };
        let output = std::path::PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR missing"))
            .join(bin_name);
        println!("cargo:rerun-if-changed=../tsbridge");
        if let Some(prebuilt) = std::env::var_os("PURECLOUD_PREBUILT_TSBRIDGE")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_file())
        {
            std::fs::copy(&prebuilt, &output).unwrap_or_else(|e| {
                panic!(
                    "failed to stage prebuilt tsbridge from {}: {e}",
                    prebuilt.display()
                )
            });
            println!("cargo:rustc-cfg=bundled_tsbridge");
        } else {
            let status = std::process::Command::new("go")
                .current_dir("../tsbridge")
                .env("CGO_ENABLED", "0")
                .env("GOOS", &target_os)
                .env("GOARCH", goarch)
                .args([
                    "build",
                    "-mod=readonly",
                    "-buildvcs=false",
                    "-trimpath",
                    "-ldflags",
                    "-s -w",
                    "-o",
                ])
                .arg(&output)
                .arg(".")
                .status()
                .unwrap_or_else(|e| {
                    panic!("{target_os} release requires Go (or PURECLOUD_PREBUILT_TSBRIDGE) to bundle Tailscale: {e}")
                });
            assert!(status.success(), "failed to build {target_os} Tailscale");
            println!("cargo:rustc-cfg=bundled_tsbridge");
        }
    }

    if target_os == "windows" && target_env == "msvc" {
        let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR missing"));
        let manifest_path = out_dir.join("cloudglass-common-controls.manifest");
        let manifest_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <dependency>
    <dependentAssembly>
      <assemblyIdentity
        type="win32"
        name="Microsoft.Windows.Common-Controls"
        version="6.0.0.0"
        processorArchitecture="*"
        publicKeyToken="6595b64144ccf1df"
        language="*"
      />
    </dependentAssembly>
  </dependency>
</assembly>
"#;
        std::fs::write(&manifest_path, manifest_xml).expect("failed to write win32 manifest");

        let windows_attrs = tauri_build::WindowsAttributes::new_without_app_manifest();
        let attrs = tauri_build::Attributes::new().windows_attributes(windows_attrs);
        tauri_build::try_build(attrs).expect("failed to run tauri-build");

        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTINPUT:{}",
            manifest_path.display()
        );
    } else {
        tauri_build::build();
    }
}
