#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    if std::env::args_os().any(|arg| arg.to_string_lossy().starts_with("--self-test")) {
        eprintln!("公开版不在用户数据目录中运行自检。");
        std::process::exit(2);
    }
    if let Err(error) = cloudglass_lib::paths::SandboxPolicy::init_process_guard() {
        eprintln!("{error}");
        std::process::exit(2);
    }
    cloudglass_lib::run()
}
