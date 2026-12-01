import { describe, expect, test } from "bun:test";
import { parseRemoteUrl } from "../src/index.ts";

describe("Storage remote URL parser", () => {
  test("parses rclone:// URLs", () => {
    expect(parseRemoteUrl("rclone://gdrive/sgit")).toEqual({
      kind: "rclone",
      rawUrl: "rclone://gdrive/sgit",
      sanitizedUrl: "rclone://gdrive/sgit",
      remoteName: "gdrive",
      remotePath: "sgit",
    });

    expect(parseRemoteUrl("rclone://r2:/team/sgit-backup/")).toEqual({
      kind: "rclone",
      rawUrl: "rclone://r2:/team/sgit-backup/",
      sanitizedUrl: "rclone://r2:/team/sgit-backup/",
      remoteName: "r2",
      remotePath: "team/sgit-backup",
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
    expect(parseRemoteUrl("webdavs://alice:s3cr3t@dav.jianguoyun.com/dav/sgit/")).toEqual({
      kind: "webdav",
      rawUrl: "webdavs://alice:s3cr3t@dav.jianguoyun.com/dav/sgit/",
      sanitizedUrl: "webdavs://dav.jianguoyun.com/dav/sgit",
      httpBaseUrl: "https://dav.jianguoyun.com/dav/sgit",
      username: "alice",
      password: "s3cr3t",
    });

    expect(parseRemoteUrl("webdav://192.168.1.10:5005/sgit")).toEqual({
      kind: "webdav",
      rawUrl: "webdav://192.168.1.10:5005/sgit",
      sanitizedUrl: "webdav://192.168.1.10:5005/sgit",
      httpBaseUrl: "http://192.168.1.10:5005/sgit",
      username: undefined,
      password: undefined,
    });
  });

  test("parses s3:// and r2:// URLs with optional query routing hints", () => {
    expect(parseRemoteUrl("s3://my-sessions/sgit/prod?region=ap-southeast-1")).toEqual({
      kind: "s3",
      provider: "s3",
      rawUrl: "s3://my-sessions/sgit/prod?region=ap-southeast-1",
      sanitizedUrl: "s3://my-sessions/sgit/prod",
      bucket: "my-sessions",
      prefix: "sgit/prod",
      endpoint: undefined,
      region: "ap-southeast-1",
      accountId: undefined,
    });

    expect(parseRemoteUrl("r2://sgit-bucket/sessions?accountId=acct123")).toEqual({
      kind: "s3",
      provider: "r2",
      rawUrl: "r2://sgit-bucket/sessions?accountId=acct123",
      sanitizedUrl: "r2://sgit-bucket/sessions",
      bucket: "sgit-bucket",
      prefix: "sessions",
      endpoint: undefined,
      region: undefined,
      accountId: "acct123",
    });
  });

  test("parses native git SSH, HTTPS, and local URLs", () => {
    expect(parseRemoteUrl("git@github.com:jonty/sgit-sessions.git")).toEqual({
      kind: "git-ssh",
      rawUrl: "git@github.com:jonty/sgit-sessions.git",
      sanitizedUrl: "git@github.com:jonty/sgit-sessions.git",
    });

    expect(parseRemoteUrl("ssh://git@gitlab.com/team/sessions.git")).toEqual({
      kind: "git-ssh",
      rawUrl: "ssh://git@gitlab.com/team/sessions.git",
      sanitizedUrl: "ssh://git@gitlab.com/team/sessions.git",
    });

    expect(parseRemoteUrl("https://github.com/jonty/sgit-sessions.git")).toEqual({
      kind: "git-https",
      rawUrl: "https://github.com/jonty/sgit-sessions.git",
      sanitizedUrl: "https://github.com/jonty/sgit-sessions.git",
    });

    expect(parseRemoteUrl("file:///mnt/nas/sgit.git")).toEqual({
      kind: "git-local",
      rawUrl: "file:///mnt/nas/sgit.git",
      sanitizedUrl: "file:///mnt/nas/sgit.git",
      localPath: "/mnt/nas/sgit.git",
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
    expect(() => parseRemoteUrl("rclone:///")).toThrow();
    expect(() => parseRemoteUrl("webdavs:///no-host")).toThrow();
    expect(() => parseRemoteUrl("s3:///no-bucket")).toThrow();
  });
});
