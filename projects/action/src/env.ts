import { existsSync } from "node:fs";
import * as path from "node:path";

export type Env = Record<string, string | undefined>;

export type Inputs = {
  /**
   * Exported as GITHUB_TOKEN, which doup uses to push & offers to plugins as the `github_token` secret. Plugins only
   * ever see a placeholder for it, see `${secret:github_token}`.
   */
  token: string;
  /** Exported as DOUP_BOT_GIT_BACKEND, when empty doup's own default is used. */
  gitBackend: string;
};

const botConfigNames = ["doupbot.json", "doupbot.yaml", "doupbot.yml"];

const gitBackends = ["git_cli", "grit"];

const isSet = (env: Env, name: string) => (env[name] ?? "") !== "";

const hasPrefix = (env: Env, prefix: string) => Object.keys(env).some((name) => name.startsWith(prefix));

/** Mirrors how doup finds its bot config, searching the given dir & every dir above it. */
export function hasBotConfigFile(startDir: string): boolean {
  for (let dir = path.resolve(startDir);; dir = path.dirname(dir)) {
    if (botConfigNames.some((name) => existsSync(path.join(dir, name)))) return true;
    if (path.dirname(dir) === dir) return false;
  }
}

/**
 * Works out the environment to run doup with.
 *
 * Out of the box doup is pointed at the repo the workflow is running in. Everything that is defaulted here yields
 * to the user, anything they have already set in the environment (eg: with a step's `env:`) is left alone.
 */
export function buildDoupEnv(inputs: Inputs, env: Env, botConfigFile: boolean): Env {
  if (inputs.gitBackend !== "" && !gitBackends.includes(inputs.gitBackend)) {
    throw new Error(`Invalid gitBackend "${inputs.gitBackend}", expected one of: ${gitBackends.join(", ")}.`);
  }

  const result: Env = { ...env };

  if (inputs.token !== "") result["GITHUB_TOKEN"] = inputs.token;
  if (inputs.gitBackend !== "") result["DOUP_BOT_GIT_BACKEND"] = inputs.gitBackend;

  // The token is handed to git over HTTPS.
  if (!isSet(env, "DOUP_BOT_AUTH__HTTPS__USER")) result["DOUP_BOT_AUTH__HTTPS__USER"] = "x-access-token";
  if (!isSet(env, "DOUP_BOT_AUTH__HTTPS__PASS")) result["DOUP_BOT_AUTH__HTTPS__PASS"] = "${env:GITHUB_TOKEN}";

  // Plugins may use the token as `${secret:github_token}`, they only ever see a placeholder that doup's proxy swaps
  // for the token in requests to GitHub.
  if (!hasPrefix(env, "DOUP_BOT_SECRETS__GITHUB_TOKEN")) {
    const server = new URL(env["GITHUB_SERVER_URL"] || "https://github.com").host;
    const hosts = server === "github.com" ? ["api.github.com", "github.com", "*.githubusercontent.com"] : [server];
    result["DOUP_BOT_SECRETS__GITHUB_TOKEN__VALUE"] = "${env:GITHUB_TOKEN}";
    hosts.forEach((host, i) => (result[`DOUP_BOT_SECRETS__GITHUB_TOKEN__HOSTS__${i}`] = host));
  }

  // A bot config file, or repos given in the env, take over deciding which repos are updated.
  if (!hasPrefix(env, "DOUP_BOT_REPOS") && !botConfigFile) {
    const server = env["GITHUB_SERVER_URL"] || "https://github.com";
    const repository = env["GITHUB_REPOSITORY"];
    if (!repository) throw new Error("GITHUB_REPOSITORY is not set, is this running inside a GitHub Actions workflow?");
    result["DOUP_BOT_REPOS__0__ORIGIN"] = `${server}/${repository}.git`;
  }

  return result;
}

/** Splits a command line into arguments the way a shell would, honouring quotes & backslash escapes. */
export function splitArgs(input: string): string[] {
  const args: string[] = [];
  let current = "";
  let inArg = false;
  let quote: '"' | "'" | undefined;

  for (let i = 0; i < input.length; i++) {
    const char = input[i]!;
    if (quote) {
      if (char === quote) {
        quote = undefined;
      } else if (char === "\\" && quote === '"' && i + 1 < input.length) {
        current += input[++i];
      } else {
        current += char;
      }
    } else if (char === '"' || char === "'") {
      quote = char;
      inArg = true;
    } else if (char === "\\" && i + 1 < input.length) {
      current += input[++i];
      inArg = true;
    } else if (/\s/.test(char)) {
      if (inArg) args.push(current);
      current = "";
      inArg = false;
    } else {
      current += char;
      inArg = true;
    }
  }

  if (quote) throw new Error(`Unterminated ${quote} quote in args: ${input}`);
  if (inArg) args.push(current);
  return args;
}
