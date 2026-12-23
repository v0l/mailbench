use clap::Parser;
use mailbench::cli::{Cli, run};
use mailbench::shell::default_data_dir;

fn main() -> eframe::Result {
    let cli = Cli::parse();
    mailbench::log::install_panic_hook();
    if cli.command.is_some() {
        if let Err(e) = run(&cli) {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    let _open_guard = mailbench::attach::OpenGuard(mailbench::attach::default_open_dir());
    mailbench::attach::install_exit_wipe(mailbench::attach::default_open_dir());
    mailbench::attach::install_panic_wipe(mailbench::attach::default_open_dir());
    #[cfg(not(target_os = "android"))]
    if !cli.demo {
        return mailbench::background::run(default_data_dir(), cli.background);
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 800.0])
            .with_title("mailbench"),
        ..Default::default()
    };
    eframe::run_native(
        "mailbench",
        options,
        Box::new(move |cc| Ok(Box::new(mailbench::app::App::new(&cc.egui_ctx)))),
    )
}
