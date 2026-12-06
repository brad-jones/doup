use clap::Subcommand;

mod init;
pub use init::init;

mod add;
pub use add::add;

mod cache;
pub use cache::cache;

mod remove;
pub use remove::remove;

mod lock;
pub use lock::lock;

mod update;
pub use update::update;

mod self_update;
pub use self_update::self_update;

/// Whether the user cancelled a cliclack prompt, eg: with Esc or Ctrl+C.
fn is_cancelled(err: &anyhow::Error) -> bool {
  err.downcast_ref::<std::io::Error>().is_some_and(|err| err.kind() == std::io::ErrorKind::Interrupted)
}

#[derive(Subcommand)]
pub enum Commands {
  Init(init::InitArgs),
  Add(add::AddArgs),
  Remove(remove::RemoveArgs),
  Lock(lock::LockArgs),
  Update(update::UpdateArgs),
  Cache(cache::CacheArgs),
  SelfUpdate(self_update::SelfUpdateArgs),
}
