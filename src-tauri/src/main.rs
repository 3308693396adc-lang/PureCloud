#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    // Resolve the independent experimental entry and any WP-00A inputs
    // before allocating a self-test runtime or entering the GUI.
    let sandbox = match purecloud_lib::paths::SandboxPolicy::init_process_guard() {
        Ok(policy) => policy.is_enabled(),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let args: Vec<_> = std::env::args_os().collect();
    if sandbox
        && args.iter().any(|arg| {
            arg == "--self-test-stage2"
                || arg == "--self-test-stage3"
                || arg == "--self-test-stage4"
        })
    {
        eprintln!("SANDBOX_VIOLATION: use --self-test for the isolated local check");
        std::process::exit(2);
    }
    if args.iter().any(|a| a == "--self-test-stage4") {
        let rt = tokio::runtime::Runtime::new().expect("创建 Tokio Runtime 失败");
        match rt.block_on(purecloud_lib::run_stage4_smoke_test()) {
            Ok(report) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_default()
                );
                std::process::exit(0);
            }
            Err(err) => {
                eprintln!("STAGE4_SMOKE_FAILED: {err}");
                std::process::exit(1);
            }
        }
    }
    if args.iter().any(|a| a == "--self-test-stage3") {
        let rt = tokio::runtime::Runtime::new().expect("创建 Tokio Runtime 失败");
        match rt.block_on(purecloud_lib::run_stage3_smoke_test()) {
            Ok(report) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_default()
                );
                std::process::exit(0);
            }
            Err(err) => {
                eprintln!("STAGE3_SMOKE_FAILED: {err}");
                std::process::exit(1);
            }
        }
    }
    if args.iter().any(|a| a == "--self-test-stage2") {
        let rt = tokio::runtime::Runtime::new().expect("创建 Tokio Runtime 失败");
        match rt.block_on(purecloud_lib::run_stage2_smoke_test()) {
            Ok(report) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&report).unwrap_or_default()
                );
                std::process::exit(0);
            }
            Err(err) => {
                eprintln!("STAGE2_SMOKE_FAILED: {err}");
                std::process::exit(1);
            }
        }
    }
    if args.iter().any(|a| a == "--self-test") {
        let rt = tokio::runtime::Runtime::new().expect("创建 Tokio Runtime 失败");
        match rt.block_on(purecloud_lib::run_headless_self_test()) {
            Ok(snap) => {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&snap).unwrap_or_default()
                );
                std::process::exit(0);
            }
            Err(err) => {
                eprintln!("SELF_TEST_FAILED: {err}");
                std::process::exit(1);
            }
        }
    }

    purecloud_lib::run()
}
