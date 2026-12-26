//! Generates the man page and the completions for shells.
//!
//! `scripts/package.sh` puts them into the downloads, and Homebrew's formula takes them from
//! here, too.

fn main() -> std::io::Result<()> {
    println!("cargo::rerun-if-changed=build.rs");
    #[cfg(feature = "cli")]
    generate()?;
    Ok(())
}

// These are the parts of killport that define the command line.
#[cfg(feature = "cli")]
#[allow(dead_code)]
#[path = "src"]
mod killport {
    pub mod cli;
    pub mod mode;
    pub mod ports;
    pub mod signal;
}
#[cfg(feature = "cli")]
use killport::{mode::Mode, ports::PortRange, signal::Signal};

#[cfg(feature = "cli")]
fn generate() -> std::io::Result<()> {
    use clap::CommandFactory;
    use clap_complete::Shell;
    use killport::cli::{EXAMPLES, EXIT_CODES};
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;

    for file in ["cli", "mode", "ports", "signal"] {
        println!("cargo::rerun-if-changed=src/{file}.rs");
    }

    let out_dir = std::env::var_os("OUT_DIR").expect("Cargo sets this");
    let out_dir = PathBuf::from(out_dir);
    let completions = out_dir.join("completions");
    fs::create_dir_all(&completions)?;
    let mut command = killport::cli::Args::command();
    for shell in [Shell::Bash, Shell::Zsh, Shell::Fish] {
        clap_complete::generate_to(shell, &mut command, "killport", &completions)?;
    }
    // With two colons, zsh takes everything after the first port for ports. Then it doesn't
    // offer the options anymore.
    let zsh = completions.join("_killport");
    let text = fs::read_to_string(&zsh)?;
    fs::write(zsh, text.replace("'*::ports", "'*:ports"))?;

    // Man pages have a section of their own for each of the texts at the end of the help.
    let command = command.after_help(None::<&str>);
    let mut page = vec![];
    clap_mangen::Man::new(command).render(&mut page)?;
    for (title, text) in [("EXIT STATUS", EXIT_CODES), ("EXAMPLES", EXAMPLES)] {
        // A simple "-" could be shown as another character, which doesn't work if it's copied.
        let text = text.replace('-', r"\-");
        writeln!(page, ".SH \"{title}\"\n.nf\n{text}\n.fi")?;
    }
    let man = out_dir.join("man");
    fs::create_dir_all(&man)?;
    fs::write(man.join("killport.1"), page)
}
