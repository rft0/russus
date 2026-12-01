// No console window on Windows.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod gui;
mod job;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    // Internal: the window relaunches us with admin rights to do the writing.
    if args.first().map(String::as_str) == Some(job::HELPER_FLAG) {
        let code = match job::parse_helper_args(&args[1..]) {
            Ok(req) => match job::run_helper(&req) {
                Ok(()) => 0,
                Err(_) => 1,
            },
            Err(_) => 2,
        };
        std::process::exit(code);
    }

    gui::run();
}
