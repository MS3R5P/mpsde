// What the program debugs with: MDB (Microchip's, with its probes and simulator) or the OPEN-ICSP
// box. Both take the same commands and answer the same way.

use crate::mdb::Out;
use crate::{icsp, mdb};
use std::sync::mpsc::Receiver;

pub enum Probe<T> {
    Mdb(mdb::Session<T>),
    Icsp(icsp::Session<T>),
}

impl<T: Send + 'static> Probe<T> {
    pub fn replies(&self) -> &Receiver<Out<T>> {
        match self {
            Probe::Mdb(s) => &s.from_worker,
            Probe::Icsp(s) => &s.from_worker,
        }
    }

    pub fn send(&self, cmd: impl Into<String>, tag: T) {
        match self {
            Probe::Mdb(s) => s.send(cmd, tag),
            Probe::Icsp(s) => s.send(cmd.into(), tag, true),
        }
    }

    // Same, but kept out of the console (periodic reads).
    pub fn send_quiet(&self, cmd: impl Into<String>, tag: T) {
        match self {
            Probe::Mdb(s) => s.send_quiet(cmd, tag),
            Probe::Icsp(s) => s.send(cmd.into(), tag, false),
        }
    }

    // At once, even while another command is waiting for its reply.
    pub fn halt(&self, loud: bool) {
        match self {
            Probe::Mdb(s) => s.urgent("Halt", loud),
            Probe::Icsp(s) => s.halt(loud),
        }
    }

    pub fn kill(&mut self) {
        match self {
            Probe::Mdb(s) => s.kill(),
            Probe::Icsp(s) => s.kill(),
        }
    }

    pub fn quit(&mut self) {
        match self {
            Probe::Mdb(s) => s.quit(),
            Probe::Icsp(s) => s.quit(),
        }
    }

    // The OPEN-ICSP session, for what only it needs: MDB knows the ELF's lines and variables itself.
    pub fn icsp(&self) -> Option<&icsp::Session<T>> {
        match self {
            Probe::Mdb(_) => None,
            Probe::Icsp(s) => Some(s),
        }
    }
}
