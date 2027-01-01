use clap::Parser;
use mailbench::cli::{Cli, run};
use mailbench::mailto::Mailto;
use mailbench::shell::default_data_dir;
use std::process::ExitCode;

fn main() -> ExitCode {
    match start() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn start() -> Result<(), Box<dyn std::error::Error>> {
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
        mailbench::background::run(default_data_dir(), cli.background, cli.mailto)?;
        return Ok(());
    }
    demo(cli.mailto)
}

#[cfg(not(target_os = "android"))]
fn demo(mailto: Option<Mailto>) -> Result<(), Box<dyn std::error::Error>> {
    egui_bench::gpu::run(
        |attempt| {
            let options = eframe::NativeOptions {
                viewport: egui::ViewportBuilder::default()
                    .with_inner_size([1280.0, 800.0])
                    .with_title("mailbench"),
                ..Default::default()
            };
            let mailto = mailto.clone();
            eframe::run_native(
                "mailbench",
                attempt.options(options),
                Box::new(move |cc| {
                    let mut app = mailbench::app::App::new(&cc.egui_ctx);
                    if let Some(link) = &mailto {
                        app.compose_mailto(link);
                    }
                    Ok(attempt.guard(cc, app))
                }),
            )
        },
        |_, _, _| mailbench::log::recovered_from_panic(),
    )?;
    Ok(())
}

#[cfg(target_os = "android")]
fn demo(_mailto: Option<Mailto>) -> Result<(), Box<dyn std::error::Error>> {
    Err("the demo window is desktop only".into())
}
