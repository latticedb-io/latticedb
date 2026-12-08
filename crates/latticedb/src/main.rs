//! LatticeDB Host binary: assembly + config (ARCHITECTURE §3). One process —
//! owns all listeners; kernel crates run on dedicated OS thread pools (ARCH §8
//! execution model).
//!
//! Surface: `init --host <dir>` — what a Host needs to start, from an empty
//! directory (SPEC-02 §12.46); `config validate <file>`, `config show
//! <profile>` and `config autodetect` (SPEC-02 §10 names the verb form;
//! §12.47 `show`); `--smoke <dir>` / `--verify <dir>` — T-111's M1 exit
//! smoke; `release` — the release check of `docs/VERSIONING.md` §9, run from
//! the repository root; `serve` — the Host over its registry (T-319).

use std::fs;
use std::path::Path;
use std::process::ExitCode;

use latticedb::config::autodetect::{DiskClass, HostSpecs, autodetect};
use latticedb::config::parse_config;
use latticedb::config::profiles;
use latticedb::host_serve;
use latticedb::init;
use latticedb::release::{self, Stage};
use latticedb::smoke;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["config", "validate", path] => match fs::read_to_string(path)
            .map_err(|e| e.to_string())
            .and_then(|t| parse_config(&t).map_err(|e| e.message))
        {
            Ok(_) => {
                println!("config OK: {path}");
                ExitCode::SUCCESS
            }
            Err(msg) => {
                eprintln!("config INVALID: {path}\n{msg}");
                ExitCode::FAILURE
            }
        },
        ["config", "show", profile] => match profiles::show_profile(profile) {
            Ok(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("config show: {}", e.message);
                ExitCode::FAILURE
            }
        },
        ["config", "autodetect"] => {
            let specs = probe_host();
            match autodetect(&specs) {
                Ok(text) => {
                    print!("{text}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("autodetect failed: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        ["init", rest @ ..] => init_command(rest),
        ["--smoke", dir] => match smoke::run(dir) {
            Ok(summary) => {
                println!(
                    "smoke OK: snapshot {} bytes, part {} bytes, last_lsn {} — two databases byte-identical, restart verified",
                    summary.snapshot_len, summary.part_len, summary.last_lsn
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("smoke FAILED: {e}");
                ExitCode::FAILURE
            }
        },
        ["release", rest @ ..] => release_command(rest),
        ["serve", rest @ ..] => {
            let rest: Vec<String> = rest.iter().map(|s| s.to_string()).collect();
            match host_serve::run(&rest) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("serve: {e}");
                    ExitCode::FAILURE
                }
            }
        }
        ["--verify", dir] => match smoke::verify(Path::new(dir)) {
            Ok(last_lsn) => {
                println!(
                    "verify OK: {dir} (last_lsn {last_lsn}) — manifest/snapshot/journal consistent"
                );
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("verify FAILED: {e}");
                ExitCode::FAILURE
            }
        },
        _ => {
            println!(
                "latticedb {} — usage:\n  latticedb config validate <path.toml>   validate a host config (strict)\n  latticedb config show <profile>         print a profile as a TOML file: dev | laptop | server | analytics\n  latticedb config autodetect              print a tuned config for this host\n  latticedb init [--system | --user | --dir <dir>]
                                            what a Host needs to start: the configuration (/etc/latticedb), the data
                                            (/var/lib/latticedb), the first database and subject (run `init --help`)
  latticedb --smoke <dir>                   run the M1 exit-criteria workload twice and verify\n  latticedb --verify <dir>                  re-open a smoke database and verify consistency\n  latticedb serve [--dir <dir>] [--profile <name> | --config <file.toml>]
                                            the Host: every registered database, the listeners, the journal clock;
                                            the configuration is found by the search order (`serve --help`)\n  latticedb release [--cut [--push]]        the release check (docs/VERSIONING.md §9): derive the next version, refuse anything else\n      [--stage alpha|beta|rc|stable] [--gates-confirmed] [--verify-tag <v…>]",
                env!("CARGO_PKG_VERSION")
            );
            ExitCode::SUCCESS
        }
    }
}

/// Host probe skeleton (T-001): CPU + RAM from the OS; disk class defaults to
/// the conservative `Hdd` until M4 packaging lands real probing
/// (see `config::autodetect` module docs).
fn probe_host() -> HostSpecs {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get() as u32)
        .unwrap_or(1)
        .max(1);
    HostSpecs {
        cpu_cores,
        ram_gib: probe_ram_gib(),
        disk_class: DiskClass::Hdd,
    }
}

fn probe_ram_gib() -> u32 {
    let Ok(text) = fs::read_to_string("/proc/meminfo") else {
        return 1;
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            let kib: u64 = rest
                .trim()
                .trim_end_matches("kB")
                .trim()
                .parse()
                .unwrap_or(0);
            return u32::try_from(kib / 1024 / 1024).unwrap_or(1).max(1);
        }
    }
    1
}

/// `latticedb init …` — the default manifest generator (SPEC-02 §12.46):
/// what it wrote, then how to start and to connect.
fn init_command(args: &[&str]) -> ExitCode {
    if args == ["--help"] || args == ["-h"] {
        println!("{}", init::INIT_USAGE);
        return ExitCode::SUCCESS;
    }
    let words: Vec<String> = args.iter().map(|s| (*s).to_string()).collect();
    let command = match init::parse_args(&words) {
        Ok(command) => command,
        Err(e) => {
            eprintln!("init: {e}");
            return ExitCode::FAILURE;
        }
    };
    let outcome = init::run(&command);
    // The subject's audit event is still in flight when the log is a file.
    if let Err(e) = latticedb::logging::flush() {
        eprintln!("init: logging: {e}");
        return ExitCode::FAILURE;
    }
    match outcome {
        Ok(initialized) => {
            print!("{}", initialized.report());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("init: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `latticedb release …` — the release check, from the repository root
/// (`docs/VERSIONING.md` §9). `--check` (the default) derives the next
/// version and verifies the repository; `--cut` tags `HEAD` with it;
/// `--push` pushes the tag; `--verify-tag <v…>` is the CI form — the tag
/// names this commit's version.
fn release_command(args: &[&str]) -> ExitCode {
    let mut cut = false;
    let mut push = false;
    let mut stage: Option<Stage> = None;
    let mut gates_confirmed = false;
    let mut verify_tag: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i] {
            "--check" => {}
            "--cut" => cut = true,
            "--push" => push = true,
            "--gates-confirmed" => gates_confirmed = true,
            "--stage" if i + 1 < args.len() => {
                i += 1;
                stage = Some(match Stage::parse(args[i]) {
                    Some(stage) => stage,
                    None => {
                        eprintln!(
                            "release: `--stage {}` is not alpha | beta | rc | stable",
                            args[i]
                        );
                        return ExitCode::FAILURE;
                    }
                });
            }
            "--verify-tag" if i + 1 < args.len() => {
                i += 1;
                verify_tag = Some(args[i]);
            }
            other => {
                eprintln!("release: unknown argument `{other}`; see `latticedb` for the usage");
                return ExitCode::FAILURE;
            }
        }
        i += 1;
    }
    if !cut && push {
        eprintln!("release: `--push` pushes the tag `--cut` makes");
        return ExitCode::FAILURE;
    }
    match run_release(release::Options {
        cut,
        push,
        stage,
        gates_confirmed,
        verify_tag,
    }) {
        Ok(report) => {
            print!("{report}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("release: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run_release(options: release::Options) -> Result<String, release::ReleaseError> {
    let dir = std::env::current_dir()
        .map_err(|e| release::ReleaseError::Refused(format!("the working directory: {e}")))?;
    release::run(&dir, options)
}
