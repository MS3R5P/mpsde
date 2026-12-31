// The build of a project that has none of its own: one compiler command worked out from the chip.
// The startup code, the linker script and the registers come from the compiler and the device pack,
// so nothing is kept here per chip.

use crate::family::{Family, core_name};
use crate::project::Config;
use std::path::Path;

pub const ELF: &str = "build/app.elf";
pub const CLEAN: &str = "rm -f build/app.elf";

fn quoted(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+=,".contains(c)) { s.into() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

// Builds every .c file next to the project file into ELF. The error says what is missing for it.
pub fn command(cfg: &Config) -> Result<String, String> {
    if cfg.device.is_empty() {
        return Err("no chip is set".into());
    }
    let family = cfg.family.ok_or_else(|| format!("{} is not a PIC or dsPIC name", cfg.device))?;
    if cfg.toolchain_bin.is_none() {
        return Err(format!("the {} compiler is not installed", cfg.toolchain_prefix.to_uppercase()));
    }
    let flags = cfg.chip_flags().ok_or_else(|| format!("no device pack found for {}", cfg.device))?;
    let mut args = vec![cfg.compiler().to_string_lossy().into_owned()];
    args.extend(flags);
    args.push("-O1".into());
    match family {
        Family::Pic8 => {}
        // the only ones that do not take the chip's linker script on their own
        Family::Pic16 | Family::Dspic33a => args.extend(["-g".into(), format!("-Wl,--script=p{}.gld", core_name(&cfg.device).to_uppercase())]),
        Family::Pic32 | Family::Pic32c => args.push("-g".into()),
    }
    // the editor greys #if branches by these
    args.extend(cfg.file.build.defines.iter().map(|d| format!("-D{}", d.trim())));
    Ok(with_sources(&args))
}

// ./ in front of each name: the compiler would take `-x.c` as an option and `@x.c` as a list of them,
// and in a project on a server others choose the names.
fn with_sources(args: &[String]) -> String {
    let args: Vec<String> = args.iter().map(|a| quoted(a)).collect();
    format!("mkdir -p build && {} ./*.c -o {ELF}", args.join(" "))
}

// Is there anything for *.c?
pub fn has_code(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|d| d.flatten().any(|e| e.path().extension().is_some_and(|x| x == "c")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::ProjectFile;

    fn resolve(pic: &str, dir: &Path) -> Config {
        let mut file = ProjectFile::new("t");
        file.pic = pic.into();
        Config::resolve(file, &dir.join("t.mpsde"))
    }

    #[test]
    fn says_what_is_missing() {
        let dir = std::env::temp_dir();
        assert_eq!(resolve("", &dir).automatic, Err("no chip is set".into()));
        assert_eq!(resolve("ATmega328P", &dir).automatic, Err("ATmega328P is not a PIC or dsPIC name".into()));
        // a PIC name no pack has, or no compiler on this computer
        let cfg = resolve("PIC16F00000", &dir);
        assert!(cfg.automatic.is_err() && cfg.build.command.is_empty() && cfg.elf.as_os_str().is_empty());
    }

    #[test]
    fn a_file_name_is_never_an_option() {
        let dir = std::env::temp_dir().join(format!("mpsde-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["-x.c", "@y.c", "main.c", "with space.c"] {
            std::fs::write(dir.join(f), "").unwrap();
        }
        let out = std::process::Command::new("sh").arg("-c").arg(with_sources(&["printf".into(), "%s|".into()])).current_dir(&dir).env("LC_ALL", "C").output().unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "./-x.c|./@y.c|./main.c|./with space.c|-o|build/app.elf|");
        std::fs::remove_dir_all(dir).unwrap();
        // nm, readelf and MDB get the ELF with its whole path
        let mut file = ProjectFile::new("t");
        file.build.elf = "-a.elf".into();
        assert_eq!(Config::resolve(file, Path::new("/p/t.mpsde")).elf, Path::new("/p/-a.elf"));
    }

    // With the installed compilers: cargo test autobuild -- --ignored --nocapture
    #[test]
    #[ignore]
    fn builds_for_every_family() {
        for pic in ["PIC16F18877", "dsPIC33CK256MP508", "PIC32MX795F512L", "PIC32CK2051SG01100"] {
            let dir = std::env::temp_dir().canonicalize().unwrap().join(format!("mpsde autobuild {pic}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            assert!(!has_code(&dir));
            std::fs::write(dir.join("main.c"), "#include <xc.h>\n\nint main(void) {\n    while (1) {\n    }\n}\n").unwrap();
            std::fs::write(dir.join("-x.c"), "int x;\n").unwrap();
            assert!(has_code(&dir));
            let cfg = resolve(pic, &dir);
            let cmd = &cfg.build.command;
            let out = std::process::Command::new("sh").arg("-c").arg(cmd).current_dir(&dir).output().unwrap();
            assert!(out.status.success() && cfg.elf == dir.join(ELF) && cfg.elf.is_file(), "{cmd}\n{}", String::from_utf8_lossy(&out.stderr));
            println!("{pic}: {cmd}");
            let app = crate::app::App::new(cfg.clone(), crate::egui::Context::default());
            let at = app.symbols.get("main").and_then(|m| app.lines.location(m.address));
            assert!(at.as_ref().is_some_and(|(f, l)| *f == dir.join("main.c") && (3..=5).contains(l)), "{at:?}");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
