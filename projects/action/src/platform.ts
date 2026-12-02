/**
 * Maps the runner's platform & CPU architecture to the target triple doup is released for.
 *
 * The action only supports Linux runners, other platforms are only supported by doup as a local developer tool.
 * We use the static musl builds as they run on any Linux runner regardless of the glibc it ships.
 */
export function targetTriple(platform: string = process.platform, arch: string = process.arch): string {
  if (platform !== "linux") {
    throw new Error(`The doup action only supports Linux runners, not ${platform}.`);
  }
  switch (arch) {
    case "x64":
      return "x86_64-unknown-linux-musl";
    case "arm64":
      return "aarch64-unknown-linux-musl";
    default:
      throw new Error(`The doup action does not support the ${arch} CPU architecture.`);
  }
}
