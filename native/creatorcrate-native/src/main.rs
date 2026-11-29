use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Write};
#[cfg(target_os = "linux")]
use std::path::Path;
use std::process::ExitCode;

#[cfg(target_os = "linux")]
mod fs_qualification;
mod protocol;

const NAME: &str = "creatorcrate-native-worker";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const TARGET: &str = env!("CREATORCRATE_NATIVE_TARGET");
const RUSTC: &str = env!("CREATORCRATE_NATIVE_RUSTC");
const PROFILE: &str = env!("CREATORCRATE_NATIVE_PROFILE");
/// Private mode for CreatorCrate's own Node.js process; deliberately absent
/// from the usage text because it is not an operator interface.
const PROTOCOL_FLAG: &str = "--protocol-stdio";
#[cfg(target_os = "linux")]
const QUALIFY_FS_FLAG: &str = "--qualify-filesystem";
#[cfg(target_os = "linux")]
const LARGE_FILE_FLAG: &str = "--large-file-bytes";
/// Controlled blocking operation used only by the Node responsiveness
/// qualification; not an operator interface, so absent from the usage text.
#[cfg(target_os = "linux")]
const BLOCKING_READ_FLAG: &str = "--qualify-blocking-read";
const IDENTITY: protocol::Identity = protocol::Identity {
    name: NAME,
    version: VERSION,
    target: TARGET,
    profile: PROFILE,
};

fn version_line() -> String {
    format!("{NAME} {VERSION}")
}

fn build_info() -> String {
    format!(
        "{}\ntarget: {TARGET}\nprofile: {PROFILE}\nrustc: {RUSTC}\n",
        version_line()
    )
}

fn usage() -> String {
    #[cfg(target_os = "linux")]
    let qualify = format!(" | {QUALIFY_FS_FLAG} <disposable-directory> [{LARGE_FILE_FLAG} <n>]");
    #[cfg(not(target_os = "linux"))]
    let qualify = "";
    format!("usage: {NAME} --version | --build-info{qualify}\n")
}

/// Parses the optional large-file size, a positive decimal byte count.
#[cfg(target_os = "linux")]
fn large_file_bytes(size: &OsString) -> Option<u64> {
    size.to_str()?.parse::<u64>().ok().filter(|n| *n > 0)
}

/// Exit status 2 follows the conventional "usage error" code. The protocol
/// session starts only for the exact private flag, so any other invocation is
/// rejected rather than silently waiting on stdin. Arguments stay `OsString` so
/// a non-UTF-8 argument is an ordinary usage error instead of a panic.
fn run(
    args: &[OsString],
    input: &mut impl Read,
    out: &mut impl Write,
    err: &mut impl Write,
) -> io::Result<u8> {
    match args {
        [flag] if flag == PROTOCOL_FLAG => Ok(protocol::serve(input, out, err, &IDENTITY)),
        [flag] if flag == "--version" || flag == "-V" => {
            writeln!(out, "{}", version_line())?;
            Ok(0)
        }
        [flag] if flag == "--build-info" => {
            write!(out, "{}", build_info())?;
            Ok(0)
        }
        #[cfg(target_os = "linux")]
        [flag, root] if flag == QUALIFY_FS_FLAG => {
            fs_qualification::qualify(Path::new(root), &Default::default(), out)
        }
        #[cfg(target_os = "linux")]
        [flag, root, size_flag, size]
            if flag == QUALIFY_FS_FLAG
                && size_flag == LARGE_FILE_FLAG
                && large_file_bytes(size).is_some() =>
        {
            let options = fs_qualification::Options {
                large_file_bytes: large_file_bytes(size).unwrap_or_default(),
            };
            fs_qualification::qualify(Path::new(root), &options, out)
        }
        #[cfg(target_os = "linux")]
        [flag, dir, name] if flag == BLOCKING_READ_FLAG && name.to_str().is_some() => {
            let name = name.to_str().unwrap_or_default();
            match fs_qualification::blocking_read(Path::new(dir), name, out) {
                Ok(code) => Ok(code),
                Err(e) => {
                    writeln!(err, "{NAME}: blocking read failed: {e}")?;
                    Ok(1)
                }
            }
        }
        _ => {
            write!(err, "{}", usage())?;
            Ok(2)
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    match run(
        &args,
        &mut io::stdin().lock(),
        &mut io::stdout().lock(),
        &mut io::stderr().lock(),
    ) {
        Ok(code) => ExitCode::from(code),
        Err(_) => ExitCode::FAILURE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invoke_os(args: &[OsString]) -> (u8, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(args, &mut io::empty(), &mut out, &mut err).unwrap();
        (
            code,
            String::from_utf8(out).unwrap(),
            String::from_utf8(err).unwrap(),
        )
    }

    fn invoke(args: &[&str]) -> (u8, String, String) {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        invoke_os(&args)
    }

    fn assert_usage_error((code, out, err): (u8, String, String)) {
        assert_eq!(code, 2);
        assert!(out.is_empty());
        assert_eq!(err, usage());
    }

    #[test]
    fn version_reports_name_and_package_version() {
        for flag in ["--version", "-V"] {
            let (code, out, err) = invoke(&[flag]);
            assert_eq!(code, 0);
            assert_eq!(out, format!("creatorcrate-native-worker {VERSION}\n"));
            assert!(err.is_empty());
        }
    }

    #[test]
    fn build_info_reports_target_profile_and_compiler() {
        let (code, out, err) = invoke(&["--build-info"]);
        assert_eq!(code, 0);
        assert!(err.is_empty());
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines[0], version_line());
        assert_eq!(lines[1], format!("target: {TARGET}"));
        assert!(TARGET.contains('-'));
        assert_eq!(lines[2], format!("profile: {PROFILE}"));
        assert!(PROFILE == "debug" || PROFILE == "release");
        assert!(lines[3].starts_with("rustc: rustc "));
        assert_eq!(lines.len(), 4);
    }

    #[test]
    fn other_invocations_are_usage_errors() {
        for args in [
            &[][..],
            &[""],
            &["--help"],
            &["serve"],
            &["--version", "extra"],
            &["-V", "--build-info"],
            &["--protocol-stdio", "extra"],
            &["--version", "--protocol-stdio"],
            &["--protocol"],
            &["--qualify-filesystem"],
            &["--qualify-filesystem", "/tmp", "extra"],
            &["--qualify-filesystem", "/tmp", "--large-file-bytes"],
            &["--qualify-filesystem", "/tmp", "--large-file-bytes", "0"],
            &["--qualify-filesystem", "/tmp", "--large-file-bytes", "-1"],
            &["--qualify-filesystem", "/tmp", "--large-file-bytes", "1k"],
            &["--qualify-filesystem", "/tmp", "--size", "1"],
            &["--qualify-blocking-read"],
            &["--qualify-blocking-read", "/tmp"],
            &["--qualify-blocking-read", "/tmp", "a", "b"],
        ] {
            assert_usage_error(invoke(args));
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn usage_names_the_filesystem_qualification() {
        assert!(
            usage()
                .contains("--qualify-filesystem <disposable-directory> [--large-file-bytes <n>]")
        );
        assert!(!usage().contains("--qualify-blocking-read"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn qualify_filesystem_reports_a_missing_root() {
        let (code, out, err) = invoke(&["--qualify-filesystem", "/nonexistent-creatorcrate-root"]);
        assert_eq!(code, 1);
        assert!(err.is_empty());
        assert!(out.contains("root: cannot open: NotFound"), "{out}");
        assert!(out.ends_with("RESULT: FAIL\n"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn blocking_read_reports_a_missing_file() {
        let (code, out, err) =
            invoke(&["--qualify-blocking-read", "/", "nonexistent-creatorcrate"]);
        assert_eq!(code, 1);
        assert!(out.is_empty());
        assert!(err.contains("blocking read failed"), "{err}");
    }

    #[test]
    fn protocol_flag_starts_a_session_that_ends_with_input() {
        let (code, out, err) = invoke(&["--protocol-stdio"]);
        assert_eq!(code, 0);
        assert!(out.is_empty());
        assert!(err.contains("protocol session started"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_arguments_are_usage_errors() {
        use std::os::unix::ffi::OsStringExt;

        let invalid = || OsString::from_vec(vec![b'-', b'-', 0xff, 0xfe]);
        assert!(invalid().to_str().is_none());
        for args in [
            vec![invalid()],
            vec![OsString::from("--version"), invalid()],
            vec![invalid(), OsString::from("--build-info")],
        ] {
            assert_usage_error(invoke_os(&args));
        }
    }
}
