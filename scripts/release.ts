#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import { $, Glob } from "bun";
import * as path from "node:path";
import { Version } from "semver-cargo";
import { z } from "zod";
import { bumpVersion } from "./bump-version";
import { publishPlugin } from "./publish-plugin";

export async function release(token: string, registry: string, version: string) {
  if (!Bun.env["CI"]) throw new Error("This assumes it is running inside the GHA pipeline.");

  console.log(`::group::Bump Version to ${version}`);

  // Add the v prefix to the git tag for the release.
  const tag = `v${version}`;

  // Bump the version numbers in the various manifests, generate a changelog, commit & push
  await bumpVersion(version);
  await $`convco changelog -u ${version} -o CHANGELOG.md`;
  await $`git config --global user.name github-actions[bot]`;
  await $`git config --global user.email github-actions[bot]@users.noreply.github.com`;
  await $`git add -A`;
  await $`git commit -m "release: ${tag}"`;
  await $`git tag ${tag}`;
  await $`git push`;
  await $`git push --tags`;

  console.log("::endgroup::");
  console.log("::group::Publishing WASM Modules");

  // Publish the WIT Contract
  await $`wkg publish ${path.join(import.meta.dir, "../artifacts/wit/doup-plugin.wasm")}`
    .env({
      WKG_CONFIG_FILE: path.join(import.meta.dir, "../wasm-pkg.toml"),
      WKG_REGISTRY_GHCR_IO_AUTH_BEARER: new TextEncoder().encode(Bun.env["GITHUB_TOKEN"]).toBase64(),
    });

  // Publish the Plugins
  for await (const pluginPath of new Glob(path.join(import.meta.dir, "../artifacts/plugins/*.wasm")).scan()) {
    await publishPlugin(token, registry, pluginPath, version);
  }

  console.log("::endgroup::");
  console.log("::group::Preparing Github release artifacts");

  // Publish the Github Release
  console.log(`mkdir -p ./release`);
  await $`mkdir -p ./release`;

  for await (const src of new Glob(path.join(import.meta.dir, "../artifacts/*/doup")).scan()) {
    const parts = src.split("/");
    const triple = parts[parts.length - 2];
    console.log(`mv ${src} ./release/doup_${triple}`);
    await $`mv ${src} ./release/doup_${triple}`;
  }

  console.log(`gzip ./release/*`);
  await $`gzip ./release/*`;

  // provide a final view of what is about to be published
  await $`tree ./release`;

  // Generate just the most recent version not the entire changelog
  // to include as the body of the Github Release.
  const releaseNotes = await $`convco changelog -m 1 -u ${version}`.text();
  console.log("\n--- Release Notes ---");
  console.log(releaseNotes);
  console.log("---\n");

  console.log("::endgroup::");
  console.log("::group::Publishing Github release");

  await $`gh release create ${tag} --notes ${releaseNotes} ./release/*`;

  console.log("::endgroup::");
}

if (import.meta.main) {
  await new Crust(import.meta.file, {
    description: `
      Performs the final release of doup, publishing all artifacts.
    `,
  })
    .extend(help(), schema())
    .flags({
      token: {
        type: "string",
        required: true,
        env: { name: "GITHUB_TOKEN" },
        description: "A github token that has the packages:write scope.",
      },
      registry: {
        type: "string",
        default: "ghcr.io/brad-jones/doup",
        description: "The OCI registry that plugins will be published to.",
      },
    })
    .args({
      name: "version",
      description: "The version number to release. Must be SemVer.",
      schema: z.string().transform((_) => Version.parse(_).toString()),
    })
    .action(async ({ flags: { token, registry }, args: { version } }) => {
      await release(token, registry, version);
    })
    .execute();
}
