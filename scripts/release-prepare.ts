#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import { $, Glob } from "bun";
import { copyFile } from "node:fs/promises";
import * as path from "node:path";
import { Version } from "semver-cargo";
import { z } from "zod";
import { bumpVersion } from "./bump-version";
import { wkgReference } from "./publish-plugin";
import { proxyImage } from "./publish-proxy";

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

/**
 * convco hard wraps long list items. Github renders those newlines as line
 * breaks in PR bodies and release notes, so we join the continuation lines
 * back onto their list item.
 */
export function unwrapListItems(markdown: string) {
  const out: string[] = [];
  let inItem = false;
  for (const line of markdown.split("\n")) {
    if (line.startsWith("* ")) {
      inItem = true;
    } else if (inItem && line.trim() !== "" && !line.startsWith("#")) {
      out[out.length - 1] += ` ${line.trim()}`;
      continue;
    } else {
      inItem = false;
    }
    out.push(line);
  }
  return out.join("\n");
}

const artifactList = z.object({
  artifacts: z.array(z.object({ id: z.number(), name: z.string() })),
});

// A row of the table.
type Row = { name: string; location: string; artifact: string };

export async function formatArtifacts(repo: string, runId: string, version: string, pluginsDir: string) {
  const { artifacts } = artifactList.parse(
    await $`gh api repos/${repo}/actions/runs/${runId}/artifacts?per_page=100`.json(),
  );

  const link = ({ id, name }: { id: number; name: string }) =>
    `[${name}](https://github.com/${repo}/actions/runs/${runId}/artifacts/${id})`;

  // Each built artifact is published to Github, see release.ts. The CLI binaries are one artifact each,
  // while the "plugins" artifact holds many files, which are each published individually.
  const binaries: Row[] = [];
  const wit: Row[] = [];
  const platformPlugins: Row[] = [];
  const ecosystemPlugins: Row[] = [];
  const action: Row[] = [];
  const proxy: Row[] = [];
  for (const artifact of artifacts.toSorted((a, b) => a.name.localeCompare(b.name))) {
    switch (artifact.name) {
      case "wit":
        wit.push({ name: `doup:plugin@${version}`, location: "Github Container Registry", artifact: link(artifact) });
        break;
      case "action":
        // Not published anywhere, the bundle & action.yml are committed to the release PR itself, which is
        // what makes `brad-jones/doup@v<version>` resolvable once the PR is merged & tagged.
        action.push({
          name: `brad-jones/doup@v${version}`,
          location: "Committed to the release PR",
          artifact: link(artifact),
        });
        break;
      case "plugins":
        for (const file of (await Array.fromAsync(new Glob("*.wasm").scan({ cwd: pluginsDir }))).toSorted()) {
          // File names look like doup_<type>_plugin_<name>.wasm
          const type = file.split("_")[1];
          (type === "platform" ? platformPlugins : ecosystemPlugins).push({
            name: wkgReference(file, version),
            location: "Github Container Registry",
            artifact: link(artifact),
          });
        }
        break;
      default:
        // The static linux builds of the proxy, published together as one multi-arch image, see release.ts.
        if (artifact.name.startsWith("proxy-")) {
          const arch = artifact.name.slice("proxy-".length).split("-")[0];
          proxy.push({
            name: `${proxyImage(version)} (${arch})`,
            location: "Github Container Registry",
            artifact: link(artifact),
          });
          break;
        }
        const ext = artifact.name.includes("-windows-") ? ".exe" : "";
        binaries.push({ name: `doup_${artifact.name}${ext}.gz`, location: "Github Release", artifact: link(artifact) });
    }
  }

  const header = { name: "Published Name", location: "Published Location", artifact: "Built Artifact" };
  const line = (row: Row) => `| ${row.name} | ${row.location} | ${row.artifact} |`;

  return [
    "<!-- doup-release-artifacts:start -->",
    "---",
    "",
    "### Release Artifacts",
    "",
    `Built by [workflow run ${runId}](https://github.com/${repo}/actions/runs/${runId}).`,
    "Merging this PR publishes exactly these artifacts.",
    "",
    line(header),
    "| --- | --- | --- |",
    ...[...binaries, ...action, ...wit, ...proxy, ...platformPlugins, ...ecosystemPlugins].map((_) =>
      line({ ..._, name: `\`${_.name}\`` })
    ),
    "",
    "<!-- doup-release-artifacts:end -->",
  ].join("\n");
}

/**
 * The GitHub Action must live at the root of the repo for `uses: brad-jones/doup@<tag>` to find it.
 * The bundle is already where action.yml expects it, in projects/action/dist, as downloaded from the build artifacts.
 * The bundle is git ignored so it can't be committed by accident, so it is force added to the index here.
 */
export async function placeAction(actionDir: string, repoRoot: string) {
  const bundle = path.join(actionDir, "dist/index.js");
  if (!(await Bun.file(bundle).exists())) {
    throw new Error(`The action bundle ${bundle} is missing, was the action artifact downloaded?`);
  }
  await copyFile(path.join(actionDir, "action.yml"), path.join(repoRoot, "action.yml"));
  await $`git add --force ${bundle}`.cwd(repoRoot);
}

export async function prepareReleasePr(
  version: string,
  repo: string,
  runId: string,
  pluginsDir: string,
  bodyFile: string,
) {
  // Bump the version numbers in the various manifests & regenerate the full changelog.
  // These changes are what gets committed to the release PR branch.
  await bumpVersion(version);
  await placeAction(path.join(import.meta.dir, "../projects/action"), path.join(import.meta.dir, ".."));
  await Bun.write("CHANGELOG.md", unwrapListItems(await $`convco changelog -u ${version}`.text()));

  // Generate just the most recent version not the entire changelog, this
  // becomes the PR body & eventually the body of the Github Release.
  // We drop the changelog preamble, leaving only the section for this version.
  const changelog = await $`convco changelog -m 1 -u ${version}`.text();
  const notes = unwrapListItems(changelog.slice(Math.max(changelog.indexOf("\n### "), 0)).trim());

  const artifacts = await formatArtifacts(repo, runId, version, pluginsDir);
  await Bun.write(bodyFile, `${notes}\n\n${artifacts}\n\n${formatMarker(runId, version)}\n`);

  console.log("\n--- Release PR Body ---");
  console.log(await Bun.file(bodyFile).text());
  console.log("---\n");
}

if (import.meta.main) {
  await new Crust(import.meta.file, {
    description: `
      Prepares the working tree for the release PR, bumping versions, placing the GitHub Action
      at the root of the repo, regenerating the changelog & writing the PR body (the proposed release notes).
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
      "plugins-dir": {
        type: "string",
        default: path.join(import.meta.dir, "../artifacts/plugins"),
        description: "Where the plugins artifact built by the run has been downloaded to.",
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
      await prepareReleasePr(version, flags.repo, flags["run-id"], flags["plugins-dir"], flags["body-file"]);
    })
    .execute();
}
