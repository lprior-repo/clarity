mod api;
mod cli;
mod data;
mod event;
mod ui;
mod workflow;

use crate::intent::interview::types::RustProfile;

pub(super) fn template_for_profile(profile: RustProfile) -> String {
  match profile {
    RustProfile::RustWebService => api::template(),
    RustProfile::RustCli => cli::template(),
    RustProfile::RustAsyncService => event::template(),
    RustProfile::RustStorage => data::template(),
    RustProfile::RustRefactor => workflow::template(),
    RustProfile::RustUi => ui::template(),
  }
}
