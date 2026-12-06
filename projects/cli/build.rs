fn main() {
  // `doup self-update` downloads the release built for the same target as the running binary, eg: gnu vs musl.
  let target = std::env::var("TARGET").expect("cargo always sets TARGET for build scripts");
  println!("cargo:rustc-env=DOUP_TARGET={target}");
  println!("cargo:rerun-if-changed=build.rs");
}
