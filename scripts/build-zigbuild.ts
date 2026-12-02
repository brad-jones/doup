#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import { $ } from "bun";
import * as fs from "node:fs/promises";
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

await new Crust(import.meta.file, {
  description: `
    Cross compiles the doup CLI for every supported target using cargo-zigbuild, timing each target.
    Everything runs inside the cargo-zigbuild docker image (it provides zig & a macOS SDK), so the only
    requirement is docker, which means this works the same locally as it does in CI.
    Binaries land in target/zigbuild/<target>/release/. The timings are printed & appended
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
  })
  .action(async ({ flags: { targets, image } }) => {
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
      "-e",
      "CARGO_TARGET_DIR=/io/target/zigbuild",
      image,
    ];

    // The container runs as root, hand the build output back to whoever ran us so it is not left root owned.
    const chown = process.getuid && process.getgid
      ? `chown -R ${process.getuid()}:${process.getgid()} /io/target/zigbuild`
      : "true";
    const inContainer = (script: string) => [...dockerRun, "sh", "-c", `${script}; status=$?; ${chown}; exit $status`];

    // Pulling the image & installing the toolchain is not part of what we are benchmarking.
    console.log("::group::setup");
    await $`docker pull ${image}`;
    const setupScript = `mkdir -p /io/target/zigbuild && rustup install --no-self-update && rustup target add ${
      targets.join(" ")
    }`;
    const setup = await $`${inContainer(setupScript)}`.nothrow();
    console.log("::endgroup::");
    if (setup.exitCode !== 0) throw new Error("Failed to set up the toolchain");

    const results: { target: string; seconds: number; ok: boolean }[] = [];
    const total = performance.now();

    // Build every target, even after a failure, so the benchmark is complete.
    for (const target of targets) {
      console.log(`::group::${target}`);
      const start = performance.now();
      const { exitCode } = await $`${inContainer(`cargo zigbuild -p doup-cli --release --target ${target}`)}`.nothrow();
      results.push({ target, seconds: (performance.now() - start) / 1000, ok: exitCode === 0 });
      console.log("::endgroup::");
    }

    // Report the timings
    const rows = results.map((r) => `| ${r.target} | ${r.ok ? "✅" : "❌"} | ${r.seconds.toFixed(1)}s |`);
    const totalSeconds = ((performance.now() - total) / 1000).toFixed(1);
    const table = [
      "| Target | Status | Time |",
      "| --- | --- | --- |",
      ...rows,
      `| **Total** | | **${totalSeconds}s** |`,
    ].join("\n");
    console.log(table);
    if (process.env.GITHUB_STEP_SUMMARY) {
      await fs.appendFile(process.env.GITHUB_STEP_SUMMARY, `## cargo-zigbuild timings\n\n${table}\n`);
    }

    const failed = results.filter((r) => !r.ok).map((r) => r.target);
    if (failed.length > 0) throw new Error(`Failed to build: ${failed.join(", ")}`);
  })
  .execute();
