//! `deskmate-server` — rendezvous + relay (ADR-0001).
//!
//! Fase 0: argument parsing and version only. The UDP/TCP listeners land in Fase 1.

use std::process::ExitCode;

const USAGE: &str = "\
deskmate-server — rendezvous + relay untuk Wekanz Deskmate

USAGE:
    deskmate-server [OPTIONS]

OPTIONS:
    --version     Cetak versi lalu keluar
    -h, --help    Cetak bantuan ini
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();

    match args
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        [flag] if *flag == "--version" || *flag == "-V" => {
            println!("deskmate-server {}", deskmate_core::VERSION);
            ExitCode::SUCCESS
        }
        [flag] if *flag == "--help" || *flag == "-h" => {
            print!("{USAGE}");
            ExitCode::SUCCESS
        }
        [] => {
            println!(
                "deskmate-server {} — belum ada listener di Fase 0 (lihat docs/tasks/phase-0.md)",
                deskmate_core::VERSION
            );
            ExitCode::SUCCESS
        }
        other => {
            eprintln!("argumen tidak dikenal: {other:?}\n\n{USAGE}");
            ExitCode::FAILURE
        }
    }
}
