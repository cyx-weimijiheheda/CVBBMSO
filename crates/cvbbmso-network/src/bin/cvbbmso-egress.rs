//! Administrator entry point for the installed Linux egress guard.

#[cfg(target_os = "linux")]
fn main() -> std::process::ExitCode {
    use clap::{Parser, Subcommand};

    #[derive(Parser)]
    struct Arguments {
        #[command(subcommand)]
        command: Operation,
    }
    #[derive(Subcommand)]
    enum Operation {
        Launch {
            #[arg(long)]
            client_pid: u32,
        },
        Recover,
    }

    let pid = match Arguments::parse().command {
        Operation::Launch { client_pid } => Some(client_pid),
        Operation::Recover => None,
    };
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| cvbbmso_network::NetworkError::Io)
        .and_then(|runtime| runtime.block_on(cvbbmso_network::run_linux_helper(pid)));
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            std::process::ExitCode::FAILURE
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
