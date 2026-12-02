import * as core from "@actions/core";
import { spawn } from "node:child_process";
import { buildDoupEnv, hasBotConfigFile, splitArgs } from "./env.ts";
import { installDoup, resolveVersion } from "./install.ts";

// Replaced with the version of the release this build is part of, see scripts/build.ts
declare const __DOUP_VERSION__: string | undefined;

function run(command: string, args: string[], env: NodeJS.ProcessEnv): Promise<number> {
  return new Promise((resolve, reject) => {
    const child = spawn(command, args, { stdio: "inherit", env });
    child.on("error", reject);
    child.on("close", (code, signal) => resolve(code ?? (signal ? 128 : 1)));
  });
}

async function main() {
  const version = resolveVersion(
    core.getInput("version"),
    typeof __DOUP_VERSION__ === "undefined" ? undefined : __DOUP_VERSION__,
  );

  const args = splitArgs(core.getInput("args"));
  if (args.length === 0) throw new Error("The args input must not be empty.");

  const env = buildDoupEnv(
    { token: core.getInput("token"), gitBackend: core.getInput("gitBackend") },
    process.env,
    hasBotConfigFile(process.cwd()),
  );
  if (env["GITHUB_TOKEN"]) core.setSecret(env["GITHUB_TOKEN"]);

  const dir = await installDoup(version);
  core.addPath(dir);

  core.info(`doup ${args.join(" ")}`);
  const code = await run(`${dir}/doup`, args, env);
  if (code !== 0) throw new Error(`doup exited with code ${code}`);
}

main().catch((error) => core.setFailed(error instanceof Error ? error.message : String(error)));
