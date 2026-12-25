// Experimental: the least a chip needs to run C code, a main.c and one compiler command. The
// startup code, the linker script and the registers come from the compiler and the device pack, so
// nothing is kept here per chip.

use crate::family::{Family, core_name};
use crate::project::Config;

pub const ELF: &str = "build/app.elf";
pub const CLEAN: &str = "rm -f build/app.elf";

fn quoted(s: &str) -> String {
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+=,".contains(c)) { s.into() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

// Builds every .c file next to the project file into ELF.
pub fn command(cfg: &Config) -> Option<String> {
    let family = cfg.family?;
    let mut args = vec![cfg.compiler().to_string_lossy().into_owned()];
    args.extend(cfg.chip_flags()?);
    args.push("-O1".into());
    match family {
        Family::Pic8 => {}
        // the only ones that do not take the chip's linker script on their own
        Family::Pic16 | Family::Dspic33a => args.extend(["-g".into(), format!("-Wl,--script=p{}.gld", core_name(&cfg.device).to_uppercase())]),
        Family::Pic32 | Family::Pic32c => args.push("-g".into()),
    }
    let args: Vec<String> = args.iter().map(|a| quoted(a)).collect();
    Some(format!("mkdir -p build && {} *.c -o {ELF}", args.join(" ")))
}

fn main_c(cfg: &Config) -> String {
    let note = match cfg.family {
        Some(Family::Pic32c) => {
            "// On a chip with TrustZone this is secure code: use the _SEC registers (PORT_SEC_REGS, not\n// PORT_REGS). Writes to the others do nothing, without an error.\n"
        }
        Some(Family::Pic8 | Family::Pic16 | Family::Dspic33a) => "// Configuration bits (#pragma config: oscillator, watchdog) are at the chip's defaults.\n",
        _ => "",
    };
    format!("// {}\n{note}#include <xc.h>\n\nint main(void) {{\n    while (1) {{\n    }}\n}}\n", cfg.device)
}

// Writes main.c next to the project file, unless there is C code already, and returns the build
// command.
pub fn create(cfg: &Config) -> Result<String, String> {
    let command = command(cfg).ok_or("the chip's device pack is not installed")?;
    let has_code = std::fs::read_dir(&cfg.dir).map_err(|e| e.to_string())?.flatten().any(|e| e.path().extension().is_some_and(|x| x == "c"));
    if !has_code {
        std::fs::write(cfg.dir.join("main.c"), main_c(cfg)).map_err(|e| format!("main.c: {e}"))?;
    }
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::ProjectFile;

    // With the installed compilers: cargo test starter -- --ignored --nocapture
    #[test]
    #[ignore]
    fn builds_for_every_family() {
        for pic in ["PIC16F18877", "dsPIC33CK256MP508", "PIC32MX795F512L", "PIC32CK2051SG01100"] {
            let dir = std::env::temp_dir().join(format!("mpsde starter {pic}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let mut file = ProjectFile::new("t");
            file.pic = pic.into();
            let cfg = Config::resolve(file, &dir.join("t.mpsde"));
            let cmd = create(&cfg).unwrap();
            let out = std::process::Command::new("sh").arg("-c").arg(&cmd).current_dir(&dir).output().unwrap();
            assert!(out.status.success() && dir.join(ELF).is_file(), "{cmd}\n{}", String::from_utf8_lossy(&out.stderr));
            println!("{pic}: {cmd}");
            // existing code is left as it is
            std::fs::write(dir.join("main.c"), "mine").unwrap();
            create(&cfg).unwrap();
            assert_eq!(std::fs::read_to_string(dir.join("main.c")).unwrap(), "mine");
            std::fs::remove_dir_all(dir).unwrap();
        }
    }
}
