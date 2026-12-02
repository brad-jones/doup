import * as core from "@actions/core";
import * as tc from "@actions/tool-cache";
import { createReadStream, createWriteStream } from "node:fs";
import { chmod } from "node:fs/promises";
import { pipeline } from "node:stream/promises";
import { createGunzip } from "node:zlib";
import { targetTriple } from "./platform.ts";

const tool = "doup";

/**
 * The version of doup to install, which is the version of the action it's self unless overridden.
 * `baked` is substituted at build time with the version of the release the action is part of.
 */
export function resolveVersion(input: string, baked: string | undefined): string {
  const version = (input || baked || "").replace(/^v/, "");
  if (version === "") {
    throw new Error("This build of the action has no version baked in, set the version input explicitly.");
  }
  return version;
}

export function downloadUrl(version: string, triple: string): string {
  return `https://github.com/brad-jones/doup/releases/download/v${version}/doup_${triple}.gz`;
}

/** Downloads (or finds in the tool cache) the given version of doup, returning the dir holding the executable. */
export async function installDoup(version: string): Promise<string> {
  const triple = targetTriple();

  const cached = tc.find(tool, version, triple);
  if (cached) {
    core.info(`Found doup ${version} in the tool cache`);
    return cached;
  }

  const url = downloadUrl(version, triple);
  core.info(`Downloading ${url}`);
  const archive = await tc.downloadTool(url);

  // Releases publish the bare executable gzipped, not a tarball.
  const executable = `${archive}.doup`;
  await pipeline(createReadStream(archive), createGunzip(), createWriteStream(executable));
  await chmod(executable, 0o755);

  return await tc.cacheFile(executable, tool, tool, version, triple);
}
