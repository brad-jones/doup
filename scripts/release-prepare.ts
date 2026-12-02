#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import { $, Glob } from "bun";
import * as path from "node:path";
import { Version } from "semver-cargo";
import { z } from "zod";
import { bumpVersion } from "./bump-version";
import { wkgReference } from "./publish-plugin";

// The release PR body ends with a hidden marker that links the PR to the workflow run that built the
// artifacts matching the PR content, preceded by a section listing those artifacts. Both are
// stripped again before the PR body is used as the GitHub Release notes.
const markerPattern = /<!--\s*doup-release\s+run-id=(\d+)\s+version=(\S+)\s*-->/;
const artifactsPattern = /<!-- doup-release-artifacts:start -->[\s\S]*?<!-- doup-release-artifacts:end -->/;

export function formatMarker(runId: string, version: string) {
  return `<!-- doup-release run-id=${runId} version=${version} -->`;
}

export function parseMarker(body: string) {
  const match = body.match(markerPattern);
  if (!match) return undefined;
  return { runId: match[1]!, version: match[2]! };
}

export function stripReleaseMetadata(body: string) {
  return body
    .replace(new RegExp(artifactsPattern, "g"), "")
    .replace(new RegExp(markerPattern, "g"), "")
    .trim() + "\n";
}

const artifactList = z.object({
  artifacts: z.array(z.object({ id: z.number(), name: z.string() })),
});

// Describes where a file from an uploaded workflow artifact ends up, see release.ts for how they are published.
function publishedAs(artifactName: string, file: string, version: string) {
  switch (artifactName) {
    case "wit":
      return `GHCR (\`doup:plugin@${version}\`)`;
    case "plugins":
      return `GHCR (\`${wkgReference(file, version)}\`)`;
    default:
      return `GitHub Release (\`doup_${artifactName}.gz\`)`;
  }
}

async function sha256(file: string) {
  return new Bun.CryptoHasher("sha256").update(await Bun.file(file).arrayBuffer()).digest("hex");
}

export async function formatArtifacts(repo: string, runId: string, version: string, artifactsDir: string) {
  const { artifacts } = artifactList.parse(
    await $`gh api repos/${repo}/actions/runs/${runId}/artifacts?per_page=100`.json(),
  );

  // One row per file, the artifacts that have been downloaded are what we are going to publish.
  const rows: string[] = [];
  for (const artifact of artifacts.toSorted((a, b) => a.name.localeCompare(b.name))) {
    const url = `https://github.com/${repo}/actions/runs/${runId}/artifacts/${artifact.id}`;
    const files = await Array.fromAsync(new Glob("*").scan({ cwd: path.join(artifactsDir, artifact.name) }));
    for (const file of files.toSorted()) {
      const digest = await sha256(path.join(artifactsDir, artifact.name, file));
      rows.push(
        `| \`${file}\` | [${artifact.name}](${url}) | ${publishedAs(artifact.name, file, version)} | \`${digest}\` |`,
      );
    }
  }

  return [
    "<!-- doup-release-artifacts:start -->",
    "---",
    "",
    "### Release Artifacts",
    "",
    `Built by [workflow run ${runId}](https://github.com/${repo}/actions/runs/${runId}).`,
    "Merging this PR publishes exactly these artifacts.",
    "",
    "| File | Artifact | Published as | SHA-256 |",
    "| --- | --- | --- | --- |",
    ...rows,
    "",
    "Digests are of the files as built, GitHub Release binaries are gzipped when published.",
    "<!-- doup-release-artifacts:end -->",
  ].join("\n");
}

export async function prepareReleasePr(
  version: string,
  repo: string,
  runId: string,
  artifactsDir: string,
  bodyFile: string,
) {
  // Bump the version numbers in the various manifests & regenerate the full changelog.
  // These changes are what gets committed to the release PR branch.
  await bumpVersion(version);
  await $`convco changelog -u ${version} -o CHANGELOG.md`;

  // Generate just the most recent version not the entire changelog, this
  // becomes the PR body & eventually the body of the Github Release.
  // We drop the changelog preamble, leaving only the section for this version.
  const changelog = await $`convco changelog -m 1 -u ${version}`.text();
  const notes = changelog.slice(Math.max(changelog.indexOf("\n### "), 0)).trim();

  const artifacts = await formatArtifacts(repo, runId, version, artifactsDir);
  await Bun.write(bodyFile, `${notes}\n\n${artifacts}\n\n${formatMarker(runId, version)}\n`);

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
      repo: {
        type: "string",
        required: true,
        env: { name: "GITHUB_REPOSITORY" },
        description: "The repository, eg: owner/name.",
      },
      "run-id": {
        type: "string",
        required: true,
        description: "The id of the workflow run that built the artifacts for this release.",
      },
      "artifacts-dir": {
        type: "string",
        default: path.join(import.meta.dir, "../artifacts"),
        description: "Where the artifacts built by the run have been downloaded to.",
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
      await prepareReleasePr(version, flags.repo, flags["run-id"], flags["artifacts-dir"], flags["body-file"]);
    })
    .execute();
}
