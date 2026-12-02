#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import { $ } from "bun";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { z } from "zod";

// Windows uses the gnu/gnullvm triples as zig can not link against the MSVC toolchain.
const allTargets = [
  "x86_64-unknown-linux-gnu",
  "x86_64-unknown-linux-musl",
  "aarch64-unknown-linux-gnu",
  "aarch64-unknown-linux-musl",
  "x86_64-pc-windows-gnu",
  "aarch64-pc-windows-gnullvm",
  "x86_64-apple-darwin",
  "aarch64-apple-darwin",
];

const repoRoot = path.join(import.meta.dir, "..");

// Remote sccache backend settings found in the environment are handed to the container. The GHA backend
// is deliberately left out, it takes precedence over WebDAV & is subject to rate limits.
const sccacheEnv = Object.keys(process.env).filter((name) => name.startsWith("SCCACHE_WEBDAV_"));

// Since rustc 1.100 the gnullvm targets link with `-nolibc --unwindlib=libunwind`, which zig cc does not act on,
// so every _Unwind_* symbol is undefined. An explicit -lunwind makes zig link its bundled libunwind.
const extraRustflags: Record<string, string> = {
  "aarch64-pc-windows-gnullvm": "-C link-arg=-lunwind",
};

// Target specific RUSTFLAGS, as a prefix for the cargo command.
const rustflagsFor = (target: string) =>
  extraRustflags[target]
    ? `CARGO_TARGET_${target.toUpperCase().replaceAll("-", "_")}_RUSTFLAGS='${extraRustflags[target]}' `
    : "";

// The image does not ship sccache, so fetch a static build into target/sccache/bin (once, it is kept between runs).
const sccacheVersion = "v0.19.0";
const sccacheBin = "/io/target/sccache/bin/sccache";
const installSccache = `[ -x ${sccacheBin} ] || { mkdir -p /io/target/sccache/bin && curl -fsSL ` +
  `https://github.com/mozilla/sccache/releases/download/${sccacheVersion}/sccache-${sccacheVersion}-$(uname -m)-unknown-linux-musl.tar.gz ` +
  `| tar -xz --strip-components=1 -C /io/target/sccache/bin sccache-${sccacheVersion}-$(uname -m)-unknown-linux-musl/sccache; }`;

await new Crust(import.meta.file, {
  description: `
    Cross compiles the doup CLI for every supported target concurrently using cargo-zigbuild, timing each target.
    Everything runs inside the cargo-zigbuild docker image (it provides zig & a macOS SDK), so the only
    requirement is docker, which means this works the same locally as it does in CI.
    Binaries land in target/zigbuild/<target>/<target>/release/. The timings are printed & appended
    to $GITHUB_STEP_SUMMARY when it is set.
  `,
})
  .extend(help(), schema())
  .flags({
    targets: {
      type: "string",
      description: "Comma separated list of rust target tuples to build. Defaults to all supported targets.",
      schema: z.string().default(allTargets.join(",")).transform((value) =>
        value.split(",").map((t) => t.trim()).filter(Boolean)
      ),
    },
    image: {
      type: "string",
      default: "ghcr.io/rust-cross/cargo-zigbuild",
      description: "The docker image to build in.",
    },
    sccache: {
      type: "boolean",
      default: true,
      description:
        "Compile through sccache. Any SCCACHE_WEBDAV_* variables in the environment (eg: on Avrea runners) are passed through to the container, otherwise it caches to target/sccache. Use --no-sccache to disable.",
    },
    "cargo-config": {
      type: "string",
      description:
        "A cargo config.toml to mount into the container, eg: ~/.cargo/config.toml on Avrea runners which points crates.io at their cache.",
    },
  })
  .action(async ({ flags: { targets, image, sccache, "cargo-config": cargoConfig } }) => {
    if (cargoConfig) {
      cargoConfig = path.resolve(cargoConfig.replace(/^~(?=\/)/, os.homedir()));
      if (!(await Bun.file(cargoConfig).exists())) throw new Error(`Cargo config not found: ${cargoConfig}`);
    }
    if (sccache) {
      console.log(
        sccacheEnv.length > 0 ? `sccache remote: ${sccacheEnv.join(", ")}` : "sccache local: target/sccache/cache",
      );
    }
    // Named volumes keep the rust toolchain & the cargo registry between runs & docker seeds a new
    // volume from the image's own content. Delete the volumes to start fresh, eg: `docker volume rm doup-zigbuild-rustup`
    const dockerRun = [
      "docker",
      "run",
      "--rm",
      "-v",
      `${repoRoot}:/io`,
      "-w",
      "/io",
      "-v",
      "doup-zigbuild-rustup:/usr/local/rustup",
      "-v",
      "doup-zigbuild-registry:/usr/local/cargo/registry",
      "-v",
      "doup-zigbuild-git:/usr/local/cargo/git",
      ...(cargoConfig ? ["-v", `${cargoConfig}:/usr/local/cargo/config.toml:ro`] : []),
      ...(sccache ? ["-e", `RUSTC_WRAPPER=${sccacheBin}`, "-e", "SCCACHE_DIR=/io/target/sccache/cache"] : []),
      ...(sccache ? sccacheEnv.flatMap((name) => ["-e", name]) : []),
      image,
    ];

    // The container runs as root, hand the build output back to whoever ran us so it is not left root owned.
    const owner = process.getuid && process.getgid ? `${process.getuid()}:${process.getgid()}` : undefined;
    const chown = (dirs: string[]) => (owner ? `chown -R ${owner} ${dirs.join(" ")}` : "true");

    // Each target gets its own cargo target dir, as cargo locks the whole dir & would otherwise run the builds
    // one at a time. The output of a target ends up at target/zigbuild/<target>/<target>/release/
    const buildInContainer = (target: string, script: string) => {
      const dir = `/io/target/zigbuild/${target}`;
      return [
        ...dockerRun.slice(0, -1),
        "-e",
        `CARGO_TARGET_DIR=${dir}`,
        image,
        "sh",
        "-c",
        `${script}; status=$?; ${chown([dir, "/io/target/sccache"])}; exit $status`,
      ];
    };

    // Pulling the image & installing the toolchain is not part of what we are benchmarking.
    console.log("::group::setup");
    await $`docker pull ${image}`;
    // sccache is installed before anything runs cargo, as RUSTC_WRAPPER points at it & cargo invokes it for `rustc -vV`
    const setupScript = [
      "mkdir -p /io/target/zigbuild /io/target/sccache",
      ...(sccache ? [installSccache] : []),
      "rustup install --no-self-update",
      `rustup target add ${targets.join(" ")}`,
      // Download the crates up front so the concurrent builds do not all fight over the registry
      "cargo fetch --locked",
    ].join(" && ");
    const setup = await $`${[
      ...dockerRun,
      "sh",
      "-c",
      `${setupScript}; status=$?; ${chown(["/io/target/zigbuild", "/io/target/sccache"])}; exit $status`,
    ]}`.nothrow();
    console.log("::endgroup::");
    if (setup.exitCode !== 0) throw new Error("Failed to set up the toolchain");

    const total = performance.now();

    // Build every target at once, failures do not stop the others so the benchmark is complete. Output is buffered
    // & printed as one group per target, once it finishes, so the logs of the targets do not interleave.
    const results = await Promise.all(targets.map(async (target) => {
      const start = performance.now();
      const { exitCode, stdout, stderr } = await $`${
        buildInContainer(target, `${rustflagsFor(target)}cargo zigbuild -p doup-cli --release --target ${target}`)
      }`.nothrow().quiet();
      const seconds = (performance.now() - start) / 1000;
      console.log(`::group::${target} (${seconds.toFixed(1)}s)\n${stdout}${stderr}\n::endgroup::`);
      return { target, seconds, ok: exitCode === 0 };
    }));

    // Report the timings
    const rows = results.map((r) => `| ${r.target} | ${r.ok ? "✅" : "❌"} | ${r.seconds.toFixed(1)}s |`);
    const totalSeconds = ((performance.now() - total) / 1000).toFixed(1);
    const table = [
      "| Target | Status | Time |",
      "| --- | --- | --- |",
      ...rows,
      `| **Total (wall clock)** | | **${totalSeconds}s** |`,
    ].join("\n");
    console.log(table);
    if (process.env.GITHUB_STEP_SUMMARY) {
      await fs.appendFile(process.env.GITHUB_STEP_SUMMARY, `## cargo-zigbuild timings\n\n${table}\n`);
    }

    const failed = results.filter((r) => !r.ok).map((r) => r.target);
    if (failed.length > 0) throw new Error(`Failed to build: ${failed.join(", ")}`);
  })
  .execute();
