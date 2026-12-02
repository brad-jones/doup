#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import { $ } from "bun";
import { Version } from "semver-cargo";
import { z } from "zod";
import { bumpVersion } from "./bump-version";

// The release PR body ends with a hidden marker that links the PR to the workflow run
// that built the artifacts matching the PR content. It is stripped again before the PR
// body is used as the GitHub Release notes.
const markerPattern = /<!--\s*doup-release\s+run-id=(\d+)\s+version=(\S+)\s*-->/;

export function formatMarker(runId: string, version: string) {
  return `<!-- doup-release run-id=${runId} version=${version} -->`;
}

export function parseMarker(body: string) {
  const match = body.match(markerPattern);
  if (!match) return undefined;
  return { runId: match[1]!, version: match[2]! };
}

export function stripMarker(body: string) {
  return body.replace(new RegExp(markerPattern, "g"), "").trim() + "\n";
}

export async function prepareReleasePr(version: string, runId: string, bodyFile: string) {
  // Bump the version numbers in the various manifests & regenerate the full changelog.
  // These changes are what gets committed to the release PR branch.
  await bumpVersion(version);
  await $`convco changelog -u ${version} -o CHANGELOG.md`;

  // Generate just the most recent version not the entire changelog, this
  // becomes the PR body & eventually the body of the Github Release.
  // We drop the changelog preamble, leaving only the section for this version.
  const changelog = await $`convco changelog -m 1 -u ${version}`.text();
  const notes = changelog.slice(Math.max(changelog.indexOf("\n### "), 0)).trim();
  await Bun.write(bodyFile, `${notes}\n\n${formatMarker(runId, version)}\n`);

  console.log("\n--- Release PR Body ---");
  console.log(await Bun.file(bodyFile).text());
  console.log("---\n");
}

if (import.meta.main) {
  await new Crust(import.meta.file, {
    description: `
      Prepares the working tree for the release PR, bumping versions, regenerating
      the changelog & writing the PR body (the proposed release notes).
    `,
  })
    .extend(help(), schema())
    .flags({
      "run-id": {
        type: "string",
        required: true,
        description: "The id of the workflow run that built the artifacts for this release.",
      },
      "body-file": {
        type: "string",
        required: true,
        description: "Where to write the PR body.",
      },
    })
    .args({
      name: "version",
      description: "The version number to release. Must be SemVer.",
      schema: z.string().transform((_) => Version.parse(_).toString()),
    })
    .action(async ({ flags, args: { version } }) => {
      await prepareReleasePr(version, flags["run-id"], flags["body-file"]);
    })
    .execute();
}
