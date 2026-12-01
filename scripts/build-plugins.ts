#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import { Glob } from "bun";
import * as path from "node:path";
import { z } from "zod";

const globPath = path.join(import.meta.dir, "../projects/plugins/*/*/Cargo.toml");

export async function buildPlugins(target: string, release: boolean) {
  for await (const manifestPath of new Glob(globPath).scan()) {
    const { package: { name } } = z.object({ package: z.object({ name: z.string() }) }).parse(
      Bun.TOML.parse(await Bun.file(manifestPath).text()),
    );

    const args = ["cargo", "build", "-p", name, "--target", target];
    if (release) args.push("--release");
    console.log(args.join(" "));

    const exitCode = await Bun.spawn(args).exited;
    if (exitCode !== 0) process.exit(exitCode);
  }
}

if (import.meta.main) {
  await new Crust(import.meta.file, {
    description: `
    Automatically discovers all official doup plugin crates under
    ${globPath}
    and builds them.
  `,
  })
    .extend(help(), schema())
    .flags({
      target: {
        type: "string",
        default: "wasm32-wasip3",
        description: "The rust target tuple.",
      },
      release: {
        type: "boolean",
        default: true,
        description: "Build artifacts in release mode, with optimizations.",
      },
    })
    .action(async ({ flags: { target, release } }) => {
      await buildPlugins(target, release);
    })
    .execute();
}
