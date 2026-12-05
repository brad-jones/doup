import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import * as path from "node:path";
import { buildDoupEnv, hasBotConfigFile, splitArgs } from "./env.ts";
import { downloadUrl, resolveVersion } from "./install.ts";
import { targetTriple } from "./platform.ts";

const inputs = { token: "tok", gitBackend: "" };
const workflowEnv = { GITHUB_REPOSITORY: "brad-jones/doup", GITHUB_SERVER_URL: "https://github.com" };

describe("targetTriple", () => {
  test("uses the static musl builds on linux", () => {
    expect(targetTriple("linux", "x64")).toBe("x86_64-unknown-linux-musl");
    expect(targetTriple("linux", "arm64")).toBe("aarch64-unknown-linux-musl");
  });

  test("rejects anything but linux", () => {
    expect(() => targetTriple("darwin", "arm64")).toThrow("only supports Linux");
    expect(() => targetTriple("win32", "x64")).toThrow("only supports Linux");
  });

  test("rejects unknown architectures", () => {
    expect(() => targetTriple("linux", "ia32")).toThrow("ia32");
  });
});

describe("buildDoupEnv", () => {
  test("points doup at the current repo by default", () => {
    const env = buildDoupEnv(inputs, workflowEnv, false);
    expect(env).toMatchObject({
      GITHUB_TOKEN: "tok",
      DOUP_BOT_AUTH__HTTPS__USER: "x-access-token",
      DOUP_BOT_AUTH__HTTPS__PASS: "${env:GITHUB_TOKEN}",
      DOUP_BOT_SECRETS__GITHUB_TOKEN__VALUE: "${env:GITHUB_TOKEN}",
      DOUP_BOT_SECRETS__GITHUB_TOKEN__HOSTS__0: "api.github.com",
      DOUP_BOT_SECRETS__GITHUB_TOKEN__HOSTS__1: "github.com",
      DOUP_BOT_SECRETS__GITHUB_TOKEN__HOSTS__2: "*.githubusercontent.com",
      DOUP_BOT_REPOS__0__ORIGIN: "https://github.com/brad-jones/doup.git",
    });
    // Plugins get the token as a secret, so repo configs need not (& by default can't) read it from the env.
    expect(env).not.toHaveProperty("DOUP_BOT_REPO_ENV__0");
  });

  test("leaves the git backend to doup unless asked", () => {
    expect(buildDoupEnv(inputs, workflowEnv, false)).not.toHaveProperty("DOUP_BOT_GIT_BACKEND");
    expect(buildDoupEnv({ ...inputs, gitBackend: "grit" }, workflowEnv, false)["DOUP_BOT_GIT_BACKEND"]).toBe("grit");
  });

  test("rejects an unknown git backend", () => {
    expect(() => buildDoupEnv({ ...inputs, gitBackend: "svn" }, workflowEnv, false)).toThrow("svn");
  });

  test("uses the server url of GitHub Enterprise", () => {
    const env = buildDoupEnv(inputs, { ...workflowEnv, GITHUB_SERVER_URL: "https://ghe.example.com" }, false);
    expect(env["DOUP_BOT_REPOS__0__ORIGIN"]).toBe("https://ghe.example.com/brad-jones/doup.git");
    expect(env["DOUP_BOT_SECRETS__GITHUB_TOKEN__HOSTS__0"]).toBe("ghe.example.com");
    expect(env).not.toHaveProperty("DOUP_BOT_SECRETS__GITHUB_TOKEN__HOSTS__1");
  });

  test("never overrides what the user has set", () => {
    const user = {
      ...workflowEnv,
      DOUP_BOT_AUTH__HTTPS__USER: "me",
      DOUP_BOT_AUTH__HTTPS__PASS: "secret",
      DOUP_BOT_REPO_ENV: "allow_any",
      DOUP_BOT_REPOS__0__ORIGIN: "https://github.com/other/repo.git",
      DOUP_BOT_GIT_BACKEND: "grit",
      DOUP_BOT_SECRETS__GITHUB_TOKEN__VALUE: "mine",
    };
    const env = buildDoupEnv(inputs, user, false);
    expect(env).toMatchObject(user);
    expect(env).not.toHaveProperty("DOUP_BOT_REPO_ENV__0");
    expect(env).not.toHaveProperty("DOUP_BOT_SECRETS__GITHUB_TOKEN__HOSTS__0");
  });

  test("does not add a repo when the repos come from elsewhere", () => {
    expect(buildDoupEnv(inputs, workflowEnv, true)).not.toHaveProperty("DOUP_BOT_REPOS__0__ORIGIN");
    const env = buildDoupEnv(inputs, { ...workflowEnv, DOUP_BOT_REPOS__1__ORIGIN: "x" }, false);
    expect(env).not.toHaveProperty("DOUP_BOT_REPOS__0__ORIGIN");
  });

  test("fails outside of a workflow", () => {
    expect(() => buildDoupEnv(inputs, {}, false)).toThrow("GITHUB_REPOSITORY");
  });
});

describe("hasBotConfigFile", () => {
  let dir: string;
  beforeEach(() => void (dir = mkdtempSync(path.join(tmpdir(), "doup-action-"))));
  afterEach(() => rmSync(dir, { recursive: true, force: true }));

  test("finds a config in the dir or above it", () => {
    expect(hasBotConfigFile(dir)).toBe(false);
    writeFileSync(path.join(dir, "doupbot.yaml"), "");
    expect(hasBotConfigFile(dir)).toBe(true);
    mkdirSync(path.join(dir, "a/b"), { recursive: true });
    expect(hasBotConfigFile(path.join(dir, "a/b"))).toBe(true);
  });
});

describe("splitArgs", () => {
  test("splits on whitespace including newlines", () => {
    expect(splitArgs("update --dry-run\n  -v")).toEqual(["update", "--dry-run", "-v"]);
  });

  test("honours quotes & escapes", () => {
    expect(splitArgs(`add "foo bar" 'baz qux' a\\ b ""`)).toEqual(["add", "foo bar", "baz qux", "a b", ""]);
  });

  test("rejects unterminated quotes", () => {
    expect(() => splitArgs(`update "oops`)).toThrow("Unterminated");
  });

  test("is empty for blank input", () => {
    expect(splitArgs("  \n ")).toEqual([]);
  });
});

describe("version", () => {
  test("prefers the input over the baked version & ignores a leading v", () => {
    expect(resolveVersion("v2.0.0", "1.0.0")).toBe("2.0.0");
    expect(resolveVersion("", "1.2.3")).toBe("1.2.3");
  });

  test("requires a version from somewhere", () => {
    expect(() => resolveVersion("", undefined)).toThrow("version");
  });

  test("downloads from the matching github release", () => {
    expect(downloadUrl("1.2.3", "x86_64-unknown-linux-musl")).toBe(
      "https://github.com/brad-jones/doup/releases/download/v1.2.3/doup_x86_64-unknown-linux-musl.gz",
    );
  });
});
