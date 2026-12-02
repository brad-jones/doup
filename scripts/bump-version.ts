#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import * as toml from "@decimalturn/toml-patch";
import { $ } from "bun";
import * as path from "node:path";
import { Version } from "semver-cargo";
import { z } from "zod";

export async function bumpVersion(version: string) {
  // Loop through every cargo crate and set its version
  const rootManifestPath = path.join(import.meta.dir, "../Cargo.toml");
  const rootManifest = z.object({ workspace: z.object({ members: z.array(z.string()) }) })
    .parse(toml.parse(await Bun.file(rootManifestPath).text()));

  for (const member of rootManifest.workspace.members) {
    const memberManifestPath = path.join(path.dirname(rootManifestPath), member, "Cargo.toml");
    const memberManifestContent = await Bun.file(memberManifestPath).text();
    const memberManifest = toml.parse(memberManifestContent);

    memberManifest.package.version = version.toString();

    await Bun.file(memberManifestPath)
      .write(toml.patch(memberManifestContent, memberManifest));

    console.log(`Bumped ${memberManifestPath}`);
  }

  // Now do the WIT Contract
  const witPath = path.join(import.meta.dir, "../projects/plugins/wit/plugin.wit");
  const wit = await Bun.file(witPath).text();
  const witUpdated = wit.replace(/^package doup:plugin@[^;]+;/m, `package doup:plugin@${version};`);
  if (!witUpdated.includes(`package doup:plugin@${version};`)) {
    throw new Error(`Could not set package version in ${witPath}`);
  }
  await Bun.write(witPath, witUpdated);
  console.log(`Bumped ${witPath}`);

  // The GitHub Action is versioned with doup, it downloads the doup release with the same version as it's own.
  const actionPath = path.join(import.meta.dir, "../projects/action/package.json");
  const action = await Bun.file(actionPath).json();
  action.version = version;
  await Bun.write(actionPath, `${JSON.stringify(action, null, 2)}\n`);
  console.log(`Bumped ${actionPath}`);

  // Refresh workspace member versions in Cargo.lock & bun.lock without touching third party deps.
  await $`cargo update --workspace`;
  await $`bun install`;
}

if (import.meta.main) {
  await new Crust(import.meta.file, {
    description: `
    Bumps all workspace packages (including the WIT contract & the GitHub Action)
    to the given version number, typically generated with convco.
  `,
  })
    .extend(help(), schema())
    .args({
      name: "version",
      description: "The version number to bump to. Must be SemVer.",
      schema: z.string().transform((_) => Version.parse(_).toString()),
    })
    .action(async ({ args: { version } }) => {
      await bumpVersion(version);
    })
    .execute();
}
