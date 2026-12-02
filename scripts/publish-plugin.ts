#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import * as path from "node:path";
import { Version } from "semver-cargo";
import { z } from "zod";

const DOUP_REPO = "https://github.com/brad-jones/doup";

export const defaultRegistry = "ghcr.io/brad-jones/doup";

/** The wkg package reference of a plugin, eg: `doup:ecosystem-plugin-cargo@0.1.6`. */
export function wkgReference(pluginPath: string, version: string) {
  return `doup:${pluginName(pluginPath)}@${version}`;
}

/** The short name of a plugin, derived from its wasm file name, eg: `ecosystem-plugin-cargo`. */
export function pluginName(pluginPath: string) {
  return path.parse(pluginPath).name.replace(/^doup_/, "").replaceAll("_", "-");
}

export async function publishPlugin(token: string, registry: string, pluginPath: string, version: string) {
  const name = pluginName(pluginPath);
  const ociReference = `${registry}/${name}:${version}`;

  if (await pluginExists(token, registry, name, version)) {
    console.log(`${wkgReference(pluginPath, version)} already exists, skipping`);
    return;
  }

  const annotations = [
    ["org.opencontainers.image.source", DOUP_REPO],
    ["org.opencontainers.image.url", DOUP_REPO],
    ["org.opencontainers.image.licenses", "MIT"],
    ["org.opencontainers.image.version", version],
    ["org.opencontainers.image.description", await getPluginDescription(pluginPath)],
  ];

  const description = await getPluginDescription(pluginPath);
  if (description) annotations.push(["org.opencontainers.image.description", description]);

  const annotationArgs = annotations.flatMap(([key, value]) => ["--annotation", `${key}=${value}`]);

  const proc = Bun.spawn(["wkg", "oci", "push", ...annotationArgs, ociReference, pluginPath], {
    env: {
      ...process.env,
      WKG_OCI_USERNAME: "doup",
      WKG_OCI_PASSWORD: token,
    },
  });

  if ((await proc.exited) !== 0) process.exit(1);

  console.log(`Published ${wkgReference(pluginPath, version)}`);
}

async function getPluginDescription(pluginPath: string) {
  const pluginParts = path.parse(pluginPath).name.split("_");
  const pluginType = pluginParts[1];
  const pluginName = pluginParts[pluginParts.length - 1];
  const pluginManifest = path.join(import.meta.dir, "../projects/plugins", pluginType, pluginName, "Cargo.toml");
  return z.object({ package: z.object({ description: z.string().optional() }) })
    .parse(Bun.TOML.parse(await Bun.file(pluginManifest).text())).package.description;
}

async function pluginExists(token: string, registry: string, name: string, version: string) {
  const [host, ...path] = registry.split("/");
  const res = await fetch(`https://${host}/v2/${path.join("/")}/${name}/manifests/${version}`, {
    method: "HEAD",
    headers: {
      Authorization: `Bearer ${new TextEncoder().encode(token).toBase64()}`,
      Accept: "application/vnd.oci.image.manifest.v1+json",
    },
  });
  if (res.status === 404) return false;
  if (res.ok) return true;
  throw new Error(`unexpected ${res.status} checking for ${name}:${version}`);
}

if (import.meta.main) {
  await new Crust(import.meta.file, {
    description: `
      Publishes a given wasm module to an OCI registry.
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
        description: "The OCI registry that the plugin will be published to.",
      },
      version: {
        type: "string",
        description: "The version number, used for the image tag. Must be SemVer.",
        schema: z.string().transform((_) => Version.parse(_).toString()),
      },
    })
    .args({
      name: "plugin",
      type: "path",
      required: true,
      description: "The path to the wasm module to publish.",
    })
    .action(async ({ flags: { token, registry, version }, args: { plugin } }) => {
      await publishPlugin(token, registry, plugin, version);
    })
    .execute();
}
