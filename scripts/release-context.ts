#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import { $ } from "bun";
import { appendFile } from "node:fs/promises";
import { z } from "zod";
import { parseMarker } from "./release-prepare";

const pullRequests = z.array(z.object({
  number: z.number(),
  body: z.string().nullable(),
  merged_at: z.string().nullable(),
  head: z.object({ ref: z.string() }),
  base: z.object({ ref: z.string() }),
}));

export async function releaseContext(repo: string, sha: string, releaseBranch: string, baseBranch: string) {
  // Find the merged release PR (if any) that produced the given commit.
  const prs = pullRequests.parse(await $`gh api repos/${repo}/commits/${sha}/pulls`.json());
  const pr = prs.find((_) => _.merged_at && _.head.ref === releaseBranch && _.base.ref === baseBranch);

  const outputs: Record<string, string> = {
    current: (await $`convco version`.text()).trim(),
    next: (await $`convco version --bump`.text()).trim(),
    release: "false",
  };

  if (pr) {
    const marker = parseMarker(pr.body ?? "");
    if (!marker) throw new Error(`Release PR #${pr.number} has no doup-release marker in its body.`);
    outputs["release"] = "true";
    outputs["pr-number"] = pr.number.toString();
    outputs["run-id"] = marker.runId;
    outputs["version"] = marker.version;
  }

  for (const [key, value] of Object.entries(outputs)) console.log(`${key}=${value}`);
  if (Bun.env["GITHUB_OUTPUT"]) {
    await appendFile(Bun.env["GITHUB_OUTPUT"], Object.entries(outputs).map(([k, v]) => `${k}=${v}\n`).join(""));
  }
}

if (import.meta.main) {
  await new Crust(import.meta.file, {
    description: `
      Determines the current & next versions & if the given commit is the merge of a
      release PR, in which case which workflow run built the artifacts that should be
      released. Results are written to $GITHUB_OUTPUT.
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
      "release-branch": {
        type: "string",
        default: "release/next",
        description: "The head branch of the release PR.",
      },
      "base-branch": {
        type: "string",
        default: "master",
        description: "The base branch of the release PR.",
      },
    })
    .args({
      name: "sha",
      description: "The commit to inspect.",
      schema: z.string(),
    })
    .action(async ({ flags, args: { sha } }) => {
      await releaseContext(flags.repo, sha, flags["release-branch"], flags["base-branch"]);
    })
    .execute();
}
