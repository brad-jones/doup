use anyhow::Result;
use assert_cmd::prelude::*;
use assert_fs::prelude::*;
use predicates::prelude::*;
use std::process::Command;

#[test]
fn test_cli_help_flag() -> Result<()> {
  let mut cmd = Command::cargo_bin("doup")?;

  cmd.arg("--help");

  cmd.assert().success().stdout(predicate::str::contains("Usage: doup"));

  Ok(())
}

#[test]
fn test_cli_lock_reports_what_it_locked() -> Result<()> {
  let repo = assert_fs::TempDir::new()?;
  repo.child(".git").create_dir_all()?;
  Command::cargo_bin("doup")?
    .args(["lock", "--dir"])
    .arg(repo.path())
    .assert()
    .failure()
    .stderr(predicate::str::contains("no doup config file found"));

  repo.child("doup.yaml").write_str("platform: { use: ./platform.wasm }\necosystems: [{ use: ./eco.wasm }]\n")?;
  Command::cargo_bin("doup")?
    .args(["lock", "--dir"])
    .arg(repo.path())
    .assert()
    .success()
    .stdout(predicate::str::contains("no package plugins to lock"));
  Ok(())
}

#[test]
fn test_cli_add_rejects_what_it_cannot_add() -> Result<()> {
  let repo = assert_fs::TempDir::new()?;
  repo.child(".git").create_dir_all()?;
  let add = |plugin: &str| -> Result<assert_cmd::assert::Assert> {
    Ok(Command::cargo_bin("doup")?.args(["add", "--dir"]).arg(repo.path()).arg(plugin).assert())
  };
  add("cargo")?.failure().stderr(predicate::str::contains("no doup config file found"));

  let config = "platform: { use: ./platform.wasm }\necosystems: [{ use: ./eco.wasm }]\n";
  repo.child("doup.yaml").write_str(config)?;
  add("./plugin.wasm")?.failure().stderr(predicate::str::contains("only published plugins can be added"));
  add("doup:platform-plugin-github")?.failure().stderr(predicate::str::contains("is a platform plugin"));
  repo.child("doup.yaml").assert(config);
  Ok(())
}

#[test]
fn test_cli_remove_rejects_what_it_cannot_remove() -> Result<()> {
  let repo = assert_fs::TempDir::new()?;
  repo.child(".git").create_dir_all()?;
  let remove = |args: &[&str]| -> Result<assert_cmd::assert::Assert> {
    Ok(Command::cargo_bin("doup")?.args(["remove", "--dir"]).arg(repo.path()).args(args).assert())
  };
  remove(&["cargo"])?.failure().stderr(predicate::str::contains("no doup config file found"));

  let config = "platform: { use: ./platform.wasm }\necosystems: [{ use: doup:ecosystem-plugin-cargo@0.1 }]\n";
  repo.child("doup.yaml").write_str(config)?;
  remove(&["./plugin.wasm"])?.failure().stderr(predicate::str::contains("only published plugins can be removed"));
  remove(&["doup:platform-plugin-github"])?.failure().stderr(predicate::str::contains("is a platform plugin"));
  remove(&["cargo@0.1"])?.failure().stderr(predicate::str::contains("plugins are removed by name alone"));
  remove(&["cargo"])?.failure().stderr(predicate::str::contains("without an ecosystem plugin"));
  remove(&["--dry-run", "npm"])?.success().stdout(predicate::str::contains("not present  npm"));
  repo.child("doup.yaml").assert(config);
  Ok(())
}

#[test]
fn test_cli_update_local_needs_a_git_repo() -> Result<()> {
  let dir = assert_fs::TempDir::new()?;
  Command::cargo_bin("doup")?
    .current_dir(dir.path())
    .args(["update", "--local", "--dry-run"])
    .assert()
    .failure()
    .stderr(predicate::str::contains("is not inside a git repository's working tree"));

  Ok(())
}

#[test]
fn test_cli_init_needs_a_terminal() -> Result<()> {
  let repo = assert_fs::TempDir::new()?;
  repo.child(".git").create_dir_all()?;
  Command::cargo_bin("doup")?
    .current_dir(repo.path())
    .arg("init")
    .stdin(std::process::Stdio::null())
    .assert()
    .failure()
    .stderr(predicate::str::contains("doup init asks questions, so needs a terminal"));
  repo.child("doup.yaml").assert(predicate::path::missing());
  Ok(())
}

#[test]
fn test_cli_self_update_needs_a_terminal_or_yes() -> Result<()> {
  Command::cargo_bin("doup")?
    .arg("self-update")
    .stdin(std::process::Stdio::null())
    .assert()
    .failure()
    .stderr(predicate::str::contains("needs a terminal, --yes skips asking"));
  Ok(())
}

#[test]
fn test_cli_cache_shows_and_clears_each_cache() -> Result<()> {
  use assert_fs::prelude::*;

  let dir = assert_fs::TempDir::new()?;
  dir.child("plugins/sha256/abc.wasm").write_str("wasm")?;
  dir
    .child("proxy/entries/key.json")
    .write_str(r#"{"url":"https://a/","status":200,"policy":{},"body":"b","size":5}"#)?;
  let doup = || -> Result<Command> {
    let mut cmd = Command::cargo_bin("doup")?;
    cmd.env("DOUP_CACHE_DIR", dir.path());
    Ok(cmd)
  };

  doup()?.args(["cache", "info"]).assert().success().stdout(predicate::str::is_match(r"plugins\s+1 entries\s+4 B")?);

  doup()?.args(["cache", "clear", "--plugins"]).assert().success().stdout("cleared the plugins cache\n");
  dir.child("plugins").assert(predicate::path::missing());
  dir.child("proxy/entries").assert(predicate::path::exists());

  doup()?.args(["cache", "clear"]).assert().success().stdout(predicate::str::contains("cleared the proxy cache"));
  dir.child("proxy/entries/key.json").assert(predicate::path::missing());
  Ok(())
}

/*
#[test]
fn test_cli_missing_argument_fails() -> Result<()> {
  let mut cmd = Command::cargo_bin("my_cli")?;

  // Invoke without arguments when one is required
  cmd
    .assert()
    .failure() // Verifies exit code is non-zero
    .code(2) // Optional: verify specific exit code (e.g., Clap's missing arg code)
    .stderr(predicate::str::contains("error: a value is required"));

  Ok(())
}

#[test]
fn test_cli_file_processing() -> Result<()> {
  // Create a temporary sandbox directory for file mutations
  let temp_dir = assert_fs::TempDir::new()?;
  let input_file = temp_dir.child("input.txt");
  input_file.write_str("Hello, E2E Testing!")?;

  let mut cmd = Command::cargo_bin("my_cli")?;
  cmd.arg("-i").arg(input_file.path());

  // Execute the command
  cmd.assert().success();

  // Verify side effects (e.g., if your CLI modifies the file or generates another)
  input_file.assert(predicate::str::contains("Processed: Hello, E2E Testing!"));

  Ok(())
}
*/
