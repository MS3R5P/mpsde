// What differs between Microchip's chip families: which XC compiler builds for them, how they
// name C symbols, how wide a data word is for MDB's memory commands, where their pack keeps the
// device header, and the compiler flag that names the chip.

use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Family {
    // PIC10/12/16/18: XC8, 8-bit data
    Pic8,
    // PIC24, dsPIC30, dsPIC33 (not 33A): XC-DSC or XC16, 16-bit data
    Pic16,
    // dsPIC33A: XC-DSC, 32-bit data
    Dspic33a,
    // PIC32M (MIPS): XC32, 32-bit data
    Pic32,
    // PIC32C (Arm Cortex-M: PIC32CK, CM, CX, CZ): XC32, 32-bit data
    Pic32c,
}

impl Family {
    // From the chip name as MDB's Device command takes it.
    pub fn of(device: &str) -> Option<Family> {
        let d = device.trim().to_ascii_uppercase();
        let d = d.strip_prefix("DS").unwrap_or(&d);
        let core = d.strip_prefix("PIC")?;
        Some(match core.get(..2)? {
            "10" | "12" | "16" | "18" => Family::Pic8,
            "24" | "30" => Family::Pic16,
            "33" if core.starts_with("33A") => Family::Dspic33a,
            "33" => Family::Pic16,
            "32" if core.starts_with("32C") => Family::Pic32c,
            "32" => Family::Pic32,
            _ => return None,
        })
    }

    pub fn label(self) -> &'static str {
        match self {
            Family::Pic8 => "8-bit PIC (XC8)",
            Family::Pic16 => "PIC24 / dsPIC (XC-DSC or XC16)",
            Family::Dspic33a => "dsPIC33A (XC-DSC)",
            Family::Pic32 => "PIC32 (XC32)",
            Family::Pic32c => "PIC32C, Arm (XC32)",
        }
    }

    // The compilers that build for this family, preferred first.
    pub fn compilers(self) -> &'static [&'static str] {
        match self {
            Family::Pic8 => &["xc8"],
            Family::Pic16 => &["xc-dsc", "xc16"],
            Family::Dspic33a => &["xc-dsc"],
            Family::Pic32 | Family::Pic32c => &["xc32"],
        }
    }

    // Bytes per word in MDB's x and write commands for data memory.
    pub fn data_unit(self) -> u32 {
        match self {
            Family::Pic8 => 1,
            Family::Pic16 => 2,
            Family::Dspic33a | Family::Pic32 | Family::Pic32c => 4,
        }
    }

    // The unit letter for MDB's x command: b, h or w.
    pub fn unit_letter(self) -> char {
        match self.data_unit() {
            1 => 'b',
            2 => 'h',
            _ => 'w',
        }
    }

    // XC8, XC16 and XC-DSC put "_" before C names in the ELF; XC32 does not.
    pub fn underscore(self) -> bool {
        !matches!(self, Family::Pic32 | Family::Pic32c)
    }

    // Program memory as its own space (`x /p`, 24-bit words): PIC24/dsPIC. PIC32 and dsPIC33A
    // read flash like data; 8-bit PICs are not supported there yet.
    pub fn program_memory(self) -> bool {
        self == Family::Pic16
    }

    // The chip flag for the compiler: -mcpu=16F18877, -mcpu=33CK256MP508, -mprocessor=32MX795F512L
    pub fn cpu_flag(self, device: &str) -> String {
        let core = core_name(device);
        match self {
            Family::Pic32 | Family::Pic32c => format!("-mprocessor={core}"),
            _ => format!("-mcpu={core}"),
        }
    }

    // The folder inside a pack that -mdfp= takes.
    pub fn dfp(self, pack: &Path) -> PathBuf {
        match self {
            Family::Pic8 => pack.join("xc8"),
            Family::Pic16 | Family::Dspic33a => pack.join("xc16"),
            Family::Pic32 | Family::Pic32c => pack.to_path_buf(),
        }
    }

    // The chip's C header in its pack.
    pub fn header(self, pack: &Path, device: &str) -> Option<PathBuf> {
        let core = core_name(device).to_ascii_lowercase();
        let (dirs, want): (Vec<PathBuf>, String) = match self {
            // xc16/support/<family>/h/p33CK256MP508.h
            Family::Pic16 | Family::Dspic33a => {
                let subs = std::fs::read_dir(pack.join("xc16/support")).ok()?;
                (subs.flatten().map(|s| s.path().join("h")).collect(), format!("p{core}.h"))
            }
            // xc8/pic/include/proc/pic16f18877.h
            Family::Pic8 => (vec![pack.join("xc8/pic/include/proc")], format!("pic{core}.h")),
            // include/proc/p32mx795f512l.h, or one folder deeper on some families
            Family::Pic32 => {
                let base = pack.join("include/proc");
                let mut dirs = vec![base.clone()];
                if let Ok(subs) = std::fs::read_dir(&base) {
                    dirs.extend(subs.flatten().map(|s| s.path()).filter(|p| p.is_dir()));
                }
                (dirs, format!("p{core}.h"))
            }
            // include/pic32ck2051sg01100.h
            Family::Pic32c => (vec![pack.join("include")], format!("pic{core}.h")),
        };
        dirs.iter().find_map(|d| {
            std::fs::read_dir(d).ok()?.flatten().map(|e| e.path()).find(|p| p.file_name().is_some_and(|n| n.to_string_lossy().to_ascii_lowercase() == want))
        })
    }

    // The linker script with the SFR addresses: only PIC24/dsPIC headers leave them out.
    pub fn sfr_linker_script(self, header: &Path) -> Option<PathBuf> {
        match self {
            Family::Pic16 | Family::Dspic33a => {
                let stem = header.file_stem()?.to_str()?;
                Some(header.parent()?.parent()?.join("gld").join(format!("{stem}.gld")))
            }
            _ => None,
        }
    }
}

// PIC16F18877 -> 16F18877, dsPIC33CK256MP508 -> 33CK256MP508, PIC32MX795F512L -> 32MX795F512L
pub fn core_name(device: &str) -> String {
    let d = device.trim();
    let d = d.strip_prefix("ds").or_else(|| d.strip_prefix("DS")).unwrap_or(d);
    let d = if d.len() > 3 && d[..3].eq_ignore_ascii_case("pic") { &d[3..] } else { d };
    d.to_string()
}
