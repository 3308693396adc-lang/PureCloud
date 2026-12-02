#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--self-test-stage4") {
        let rt = tokio::runtime::Runtime::new().expect("创建 Tokio Runtime 失败");
        match rt.block_on(cloudglass_lib::run_stage4_smoke_test()) {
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
        match rt.block_on(cloudglass_lib::run_stage3_smoke_test()) {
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
        match rt.block_on(cloudglass_lib::run_stage2_smoke_test()) {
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
        match rt.block_on(cloudglass_lib::run_headless_self_test()) {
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

    cloudglass_lib::run()
}
