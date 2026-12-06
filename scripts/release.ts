#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import { $, Glob } from "bun";
import * as path from "node:path";
import { Version } from "semver-cargo";
import { z } from "zod";
import { defaultRegistry, publishPlugin } from "./publish-plugin";
import { publishProxy } from "./publish-proxy";
import { parseMarker, stripReleaseMetadata } from "./release-prepare";

export async function release(token: string, registry: string, version: string, prNumber: string) {
  if (!Bun.env["CI"]) throw new Error("This assumes it is running inside the GHA pipeline.");

  console.log(`::group::Validating release PR #${prNumber}`);

  // Add the v prefix to the git tag for the release.
  const tag = `v${version}`;

  // The release PR body is the proposed changelog, which may have been edited by hand,
  // it becomes the body of the Github Release (minus the artifacts table & hidden marker).
  const prBody = await $`gh pr view ${prNumber} --json body --jq .body`.text();
  const marker = parseMarker(prBody);
  if (marker?.version !== version) {
    throw new Error(`Release PR #${prNumber} is for version ${marker?.version}, expected ${version}.`);
  }
  const releaseNotes = stripReleaseMetadata(prBody);

  // The artifacts we are about to publish were built with the version from the PR,
  // make sure the commit being released agrees, otherwise we would publish the wrong thing.
  const wit = await Bun.file(path.join(import.meta.dir, "../projects/plugins/wit/plugin.wit")).text();
  if (!wit.includes(`package doup:plugin@${version};`)) {
    throw new Error(`The checked out commit does not contain version ${version}.`);
  }

  // `uses: brad-jones/doup@<tag>` needs these at the root of the tagged commit, committed by the release PR.
  for (const file of ["action.yml", "projects/action/dist/index.js"]) {
    if (!(await Bun.file(path.join(import.meta.dir, "..", file)).exists())) {
      throw new Error(`The checked out commit does not contain ${file}.`);
    }
  }

  console.log("\n--- Release Notes ---");
  console.log(releaseNotes);
  console.log("---\n");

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
  console.log("::group::Publishing the proxy image");

  await publishProxy(token, registry, version, path.join(import.meta.dir, "../artifacts"));

  console.log("::endgroup::");
  console.log("::group::Preparing Github release artifacts");

  // Publish the Github Release
  console.log(`mkdir -p ./release`);
  await $`mkdir -p ./release`;

  for await (const src of new Glob(path.join(import.meta.dir, "../artifacts/*/{doup,doup.exe}")).scan()) {
    const parts = src.split("/");
    const triple = parts[parts.length - 2];
    // Windows builds keep their .exe, `doup self-update` looks for `doup_<triple>[.exe].gz`.
    const ext = src.endsWith(".exe") ? ".exe" : "";
    console.log(`mv ${src} ./release/doup_${triple}${ext}`);
    await $`mv ${src} ./release/doup_${triple}${ext}`;
  }

  console.log(`gzip ./release/*`);
  await $`gzip ./release/*`;

  // provide a final view of what is about to be published
  await $`tree ./release`;

  console.log("::endgroup::");
  console.log("::group::Publishing Github release");

  // Creates the tag too, pointing at the commit that the release PR was merged as.
  const sha = (await $`git rev-parse HEAD`.text()).trim();
  await $`gh release create ${tag} --target ${sha} --notes ${releaseNotes} ./release/*`;

  console.log("::endgroup::");
}

if (import.meta.main) {
  await new Crust(import.meta.file, {
    description: `
      Performs the final release of doup, publishing all artifacts. Run after the release PR is merged.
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
        default: defaultRegistry,
        description: "The OCI registry that plugins will be published to.",
      },
    })
    .args({
      name: "version",
      description: "The version number to release. Must be SemVer.",
      schema: z.string().transform((_) => Version.parse(_).toString()),
    })
    .args({
      name: "pr",
      description: "The number of the merged release PR, its body is used as the release notes.",
      schema: z.string(),
    })
    .action(async ({ flags: { token, registry }, args: { version, pr } }) => {
      await release(token, registry, version, pr);
    })
    .execute();
}
