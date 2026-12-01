import { describe, expect, test } from "bun:test";
import { parseRemoteUrl, toHumaRemoteUrl } from "../src/index.ts";

describe("Storage remote URL parser", () => {
  test("parses huma:// and huma+http:// URLs and normalizes HTTP host URLs", () => {
    expect(parseRemoteUrl("huma://my-huma.workers.dev/")).toEqual({
      kind: "huma",
      rawUrl: "huma://my-huma.workers.dev/",
      sanitizedUrl: "huma://my-huma.workers.dev",
      httpBaseUrl: "https://my-huma.workers.dev",
    });

    expect(parseRemoteUrl("huma+http://127.0.0.1:8787/hub/")).toEqual({
      kind: "huma",
      rawUrl: "huma+http://127.0.0.1:8787/hub/",
      sanitizedUrl: "huma+http://127.0.0.1:8787/hub",
      httpBaseUrl: "http://127.0.0.1:8787/hub",
    });

    expect(toHumaRemoteUrl("https://huma-host.you.workers.dev/")).toEqual({
      remoteUrl: "huma://huma-host.you.workers.dev",
      httpBaseUrl: "https://huma-host.you.workers.dev",
    });

    expect(toHumaRemoteUrl("127.0.0.1:8787")).toEqual({
      remoteUrl: "huma+http://127.0.0.1:8787",
      httpBaseUrl: "http://127.0.0.1:8787",
    });

    expect(parseRemoteUrl("cf-r2://huma-storage")).toEqual({
      kind: "cf-r2",
      rawUrl: "cf-r2://huma-storage",
      sanitizedUrl: "cf-r2://huma-storage",
      bucket: "huma-storage",
      prefix: "",
    });

    expect(parseRemoteUrl("cf-r2://huma-storage/team/prod/")).toEqual({
      kind: "cf-r2",
      rawUrl: "cf-r2://huma-storage/team/prod/",
      sanitizedUrl: "cf-r2://huma-storage/team/prod",
      bucket: "huma-storage",
      prefix: "team/prod",
    });
  });

  test("parses rclone:// URLs", () => {
    expect(parseRemoteUrl("rclone://gdrive/huma")).toEqual({
      kind: "rclone",
      rawUrl: "rclone://gdrive/huma",
      sanitizedUrl: "rclone://gdrive/huma",
      remoteName: "gdrive",
      remotePath: "huma",
    });

    expect(parseRemoteUrl("rclone://r2:/team/huma-backup/")).toEqual({
      kind: "rclone",
      rawUrl: "rclone://r2:/team/huma-backup/",
      sanitizedUrl: "rclone://r2:/team/huma-backup/",
      remoteName: "r2",
      remotePath: "team/huma-backup",
    });

    expect(parseRemoteUrl("rclone://crypt-gdrive")).toEqual({
      kind: "rclone",
      rawUrl: "rclone://crypt-gdrive",
      sanitizedUrl: "rclone://crypt-gdrive",
      remoteName: "crypt-gdrive",
      remotePath: "",
    });
  });

  test("parses webdav:// and webdavs:// URLs and strips embedded credentials", () => {
    expect(parseRemoteUrl("webdavs://alice:s3cr3t@dav.jianguoyun.com/dav/huma/")).toEqual({
      kind: "webdav",
      rawUrl: "webdavs://alice:s3cr3t@dav.jianguoyun.com/dav/huma/",
      sanitizedUrl: "webdavs://dav.jianguoyun.com/dav/huma",
      httpBaseUrl: "https://dav.jianguoyun.com/dav/huma",
      username: "alice",
      password: "s3cr3t",
    });

    expect(parseRemoteUrl("webdav://192.168.1.10:5005/huma")).toEqual({
      kind: "webdav",
      rawUrl: "webdav://192.168.1.10:5005/huma",
      sanitizedUrl: "webdav://192.168.1.10:5005/huma",
      httpBaseUrl: "http://192.168.1.10:5005/huma",
      username: undefined,
      password: undefined,
    });
  });

  test("parses s3:// and r2:// URLs with optional query routing hints", () => {
    expect(parseRemoteUrl("s3://my-sessions/huma/prod?region=ap-southeast-1")).toEqual({
      kind: "s3",
      provider: "s3",
      rawUrl: "s3://my-sessions/huma/prod?region=ap-southeast-1",
      sanitizedUrl: "s3://my-sessions/huma/prod",
      bucket: "my-sessions",
      prefix: "huma/prod",
      endpoint: undefined,
      region: "ap-southeast-1",
      accountId: undefined,
    });

    expect(parseRemoteUrl("r2://huma-bucket/sessions?accountId=acct123")).toEqual({
      kind: "s3",
      provider: "r2",
      rawUrl: "r2://huma-bucket/sessions?accountId=acct123",
      sanitizedUrl: "r2://huma-bucket/sessions",
      bucket: "huma-bucket",
      prefix: "sessions",
      endpoint: undefined,
      region: undefined,
      accountId: "acct123",
    });
  });

  test("parses native git SSH, HTTPS, and local URLs", () => {
    expect(parseRemoteUrl("git@github.com:jonty/huma-sessions.git")).toEqual({
      kind: "git-ssh",
      rawUrl: "git@github.com:jonty/huma-sessions.git",
      sanitizedUrl: "git@github.com:jonty/huma-sessions.git",
    });

    expect(parseRemoteUrl("ssh://git@gitlab.com/team/sessions.git")).toEqual({
      kind: "git-ssh",
      rawUrl: "ssh://git@gitlab.com/team/sessions.git",
      sanitizedUrl: "ssh://git@gitlab.com/team/sessions.git",
    });

    expect(parseRemoteUrl("https://github.com/jonty/huma-sessions.git")).toEqual({
      kind: "git-https",
      rawUrl: "https://github.com/jonty/huma-sessions.git",
      sanitizedUrl: "https://github.com/jonty/huma-sessions.git",
    });

    expect(parseRemoteUrl("file:///mnt/nas/huma.git")).toEqual({
      kind: "git-local",
      rawUrl: "file:///mnt/nas/huma.git",
      sanitizedUrl: "file:///mnt/nas/huma.git",
      localPath: "/mnt/nas/huma.git",
    });

    expect(parseRemoteUrl("/tmp/local-remote.git")).toEqual({
      kind: "git-local",
      rawUrl: "/tmp/local-remote.git",
      sanitizedUrl: "/tmp/local-remote.git",
      localPath: "/tmp/local-remote.git",
    });
  });

  test("rejects empty or invalid URLs", () => {
    expect(() => parseRemoteUrl("   ")).toThrow();
    expect(() => parseRemoteUrl("huma:///no-host")).toThrow();
    expect(() => parseRemoteUrl("cf-r2:///no-bucket")).toThrow();
    expect(() => parseRemoteUrl("rclone:///")).toThrow();
    expect(() => parseRemoteUrl("webdavs:///no-host")).toThrow();
    expect(() => parseRemoteUrl("s3:///no-bucket")).toThrow();
  });
});
