mod device;
mod library;
mod protocol;
mod sim;
mod ui;
mod worker;

use protocol::Model;

fn main() -> eframe::Result {
    let mut simulate = None;
    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            "--simulate" | "--simulate=protein" => simulate = Some(Model::Protein),
            "--simulate=crema" => simulate = Some(Model::Crema),
            "--version" => {
                println!("piccalilli {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => {
                println!("Usage: piccalilli [--simulate[=protein|crema]] [--version]\n\n  --simulate  Start with a simulated synth, a Protein unless you choose the Crema");
                std::process::exit(if arg == "--help" { 0 } else { 2 });
            }
        }
    }
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Piccalilli")
            .with_app_id("piccalilli")
            .with_inner_size([1080.0, 720.0])
            .with_min_inner_size([820.0, 480.0]),
        ..Default::default()
    };
    eframe::run_native("piccalilli", options, Box::new(move |cc| Ok(Box::new(ui::App::new(cc, simulate)))))
}
