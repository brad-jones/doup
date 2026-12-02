#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import * as path from "node:path";
import { z } from "zod";

const projectDir = path.join(import.meta.dir, "..");

export async function buildAction(outFile: string) {
  const { version } = z.object({ version: z.string() }).parse(
    await Bun.file(path.join(projectDir, "package.json")).json(),
  );

  // Github runs the bundle as is, there is no npm install step, so everything is bundled into the one file.
  // The version of the action is the version of doup, bake it in so the action knows what to download.
  const result = await Bun.build({
    entrypoints: [path.join(projectDir, "src/main.ts")],
    outdir: path.dirname(outFile),
    naming: path.basename(outFile),
    target: "node",
    format: "esm",
    minify: false,
    define: { __DOUP_VERSION__: JSON.stringify(version) },
  });

  if (!result.success) {
    for (const log of result.logs) console.error(log);
    throw new Error("Failed to bundle the action.");
  }

  console.log(`Built ${outFile} (doup ${version})`);
}

if (import.meta.main) {
  await new Crust(import.meta.file, {
    description: `
      Bundles the GitHub Action into a single file, baking in the version of doup that it will download.
    `,
  })
    .extend(help(), schema())
    .flags({
      out: {
        type: "string",
        default: path.join(projectDir, "dist/index.js"),
        description: "Where to write the bundle.",
      },
    })
    .action(async ({ flags }) => {
      await buildAction(flags.out);
    })
    .execute();
}
