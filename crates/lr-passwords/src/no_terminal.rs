use zeroize::Zeroizing;

use crate::{Error, Result};

pub(crate) enum Terminal {}

impl Terminal {
    pub(crate) fn start(_: &std::process::Command) -> Result<Self> {
        Err(Error::Failed("A phone cannot do that".into()))
    }
    pub(crate) fn shown(&self) -> Zeroizing<String> {
        match *self {}
    }
    pub(crate) fn enter(&mut self, _: &str) -> Result<()> {
        match *self {}
    }
    pub(crate) fn press(&mut self, _: &str) -> Result<()> {
        match *self {}
    }
    pub(crate) async fn ended(&mut self) -> bool {
        match *self {}
    }
}
