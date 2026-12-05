#!/usr/bin/env bun
import { Crust } from "@crustjs/core";
import { help, schema } from "@crustjs/extensions";
import { $ } from "bun";
import * as path from "node:path";
import { Version } from "semver-cargo";
import { z } from "zod";
import { defaultRegistry } from "./publish-plugin";

const DOUP_REPO = "https://github.com/brad-jones/doup";

/** The static linux builds of the proxy, by the docker platform architecture they're for. */
const builds = { amd64: "x86_64-unknown-linux-musl", arm64: "aarch64-unknown-linux-musl" } as const;

/** The image of the proxy, which every doup of the same version runs, see projects/plugins/host/src/network.rs. */
export function proxyImage(version: string, registry: string = defaultRegistry): string {
  return `${registry}/proxy:${version}`;
}

/**
 * Publishes the multi-arch proxy image, from the static builds downloaded to `artifactsDir/proxy-<target>/doup-proxy`
 * (see the build job in ci-cd.yaml). Uses the `release` stage of projects/proxy/Dockerfile, which only copies the
 * binaries in, so no emulation is needed to build for every architecture.
 */
export async function publishProxy(token: string, registry: string, version: string, artifactsDir: string) {
  // Lay the builds out as the Dockerfile expects: <arch>/doup-proxy.
  const context = path.join(artifactsDir, "proxy-image");
  for (const [arch, target] of Object.entries(builds)) {
    await $`install -D -m 0755 ${path.join(artifactsDir, `proxy-${target}`, "doup-proxy")} ${
      path.join(context, arch, "doup-proxy")
    }`;
  }

  // Log in to the registry, its host is the first segment of the registry, eg: ghcr.io.
  const host = registry.split("/")[0]!;
  const user = Bun.env["GITHUB_ACTOR"] ?? "x-access-token";
  await $`docker login ${host} -u ${user} --password-stdin < ${new Response(token)}`;

  // Build & push every architecture as one image.
  const image = proxyImage(version, registry);
  const dockerfile = path.join(import.meta.dir, "../projects/proxy/Dockerfile");
  await $`docker buildx build ${[
    "--platform",
    Object.keys(builds).map((arch) => `linux/${arch}`).join(","),
    "--target",
    "release",
    "--file",
    dockerfile,
    "--label",
    `org.opencontainers.image.source=${DOUP_REPO}`,
    "--label",
    `org.opencontainers.image.url=${DOUP_REPO}`,
    "--label",
    "org.opencontainers.image.licenses=MIT",
    "--label",
    `org.opencontainers.image.version=${version}`,
    "--label",
    "org.opencontainers.image.description=The proxy every container a doup plugin runs reaches the network through.",
    "--tag",
    image,
    "--push",
    context,
  ]}`;
  console.log(`published ${image}`);
}

if (import.meta.main) {
  await new Crust(import.meta.file, {
    description: "Publishes the multi-arch doup-proxy image from its static linux builds.",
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
        description: "The OCI registry that the image is published to, it's named `<registry>/proxy`.",
      },
      artifacts: {
        type: "string",
        default: path.join(import.meta.dir, "../artifacts"),
        description: "Where the `proxy-<target>` build artifacts have been downloaded to.",
      },
    })
    .args({
      name: "version",
      description: "The version number to publish, used for the image tag. Must be SemVer.",
      schema: z.string().transform((_) => Version.parse(_).toString()),
    })
    .action(async ({ flags: { token, registry, artifacts }, args: { version } }) => {
      await publishProxy(token, registry, version, artifacts);
    })
    .execute();
}
