use std::sync::atomic::AtomicBool;
use vgc_core::solver::persistent::cli;

static STOP: AtomicBool = AtomicBool::new(false);

#[cfg(unix)]
fn install_handlers() -> std::io::Result<()> {
    use std::ffi::c_int;
    use std::sync::atomic::Ordering;
    unsafe extern "C" {
        fn signal(sig: c_int, handler: extern "C" fn(c_int)) -> usize;
    }
    extern "C" fn interrupt(_: c_int) {
        STOP.store(true, Ordering::Relaxed);
    }
    for sig in [2, 15] {
        // SAFETY: POSIX SIGINT and SIGTERM. The static C callback only
        // sets a lock-free flag. Normal code performs all checkpoint I/O.
        if unsafe { signal(sig, interrupt) } == usize::MAX {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

fn main() -> std::io::Result<()> {
    #[cfg(unix)]
    install_handlers()?;
    match cli::run(std::env::args().skip(1), &STOP) {
        Ok(report) => println!("{report}"),
        Err(err) => {
            eprintln!("vgc-proof error {err:?}\n{}", cli::USAGE);
            std::process::exit(1);
        }
    }
    Ok(())
}
