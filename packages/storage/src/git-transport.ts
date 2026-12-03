import { existsSync } from "node:fs";
import { join } from "node:path";
import { type HumaRepository, reconcileBranches } from "@huma/core";
import { adoptRemoteBranchTip, canSafelyAdoptRemoteHistory } from "./adopt.ts";
import {
  LocalDirectoryBlobStore,
  syncBlobsDown,
  syncBlobsDownForRefs,
  syncBlobsUp,
} from "./blobs.ts";
import { resolveRemoteEncryptionSecret } from "./crypto-codec.ts";
import { autoFoldRemoteDeviceBranches } from "./object-bundle-transport.ts";
import {
  type BlobStore,
  type FetchBlobsForRefResult,
  parseRemoteUrl,
  type StorageSyncOptions,
  type StorageSyncResult,
  type StorageTransport,
} from "./types.ts";

export class GitStorageTransport implements StorageTransport {
  readonly kind = "git" as const;
  readonly remoteName: string;
  readonly url: string;
  private readonly repo: HumaRepository;
  private readonly blobStore: BlobStore | null;

  constructor(repo: HumaRepository, remoteName: string, url: string, blobStore?: BlobStore | null) {
    this.repo = repo;
    this.remoteName = remoteName;
    this.url = url;

    if (blobStore !== undefined) {
      this.blobStore = blobStore;
    } else {
      const parsed = parseRemoteUrl(url);
      if (parsed.kind === "git-local" && existsSync(parsed.localPath)) {
        this.blobStore = new LocalDirectoryBlobStore(join(parsed.localPath, "huma-blobs"), {
          resolveSecret: () =>
            resolveRemoteEncryptionSecret({
              repo: this.repo,
              remoteName: this.remoteName,
            }),
        });
      } else {
        this.blobStore = null;
      }
    }
  }

  async ensureGitRemote(): Promise<void> {
    const remotes = await this.repo.git.listRemotes();
    const existing = remotes.find((r) => r.name === this.remoteName);
    if (!existing) {
      await this.repo.git.addRemote(this.remoteName, this.url);
    } else if (existing.fetchUrl !== this.url || existing.pushUrl !== this.url) {
      await this.repo.git.setRemoteUrl(this.remoteName, this.url);
    }
  }

  async verify(): Promise<{ ok: boolean; message?: string }> {
    await this.ensureGitRemote();
    const res = await this.repo.git.exec(["ls-remote", "--heads", this.remoteName], {
      allowFailure: true,
    });
    if (res.exitCode !== 0) {
      return {
        ok: false,
        message: res.stderr.trim() || `Unable to reach git remote "${this.url}"`,
      };
    }
    return { ok: true, message: `Git remote "${this.remoteName}" (${this.url}) is reachable.` };
  }

  async lsRemote(): Promise<Record<string, string>> {
    await this.ensureGitRemote();
    const res = await this.repo.git.exec(["ls-remote", this.remoteName], { allowFailure: true });
    const refs: Record<string, string> = {};
    if (res.exitCode !== 0) {
      return refs;
    }
    for (const line of res.stdout.split(/\r?\n/)) {
      const match = /^([a-f0-9]{40})\s+(\S+)$/.exec(line.trim());
      if (match) {
        refs[match[2]!] = match[1]!;
      }
    }
    return refs;
  }

  async push(options?: StorageSyncOptions): Promise<StorageSyncResult> {
    this.repo.ensureInitialized();
    await this.ensureGitRemote();

    const config = this.repo.loadConfig();
    const branch = options?.branch ?? (await this.repo.git.getCurrentBranch()) ?? config.defaultBranch;
    const localCommit = await this.repo.git.resolveRef(`refs/heads/${branch}`);
    if (!localCommit) {
      throw new Error(`Local branch "${branch}" does not exist.`);
    }

    // Fetch remote refs & tags to check ancestry safely
    await this.repo.git.exec(["fetch", this.remoteName, "--tags"], { allowFailure: true });
    const remoteRefs = await this.lsRemote();
    const remoteBranchRef = `refs/heads/${branch}`;
    const remoteCommit = remoteRefs[remoteBranchRef] ?? null;

    let blobsUploaded = 0;
    let missingLocalBlobs: string[] = [];
    if (this.blobStore) {
      const up = await syncBlobsUp(this.repo, localCommit, this.blobStore, {
        concurrency: options?.concurrency,
        pacingDelayMs: options?.pacingDelayMs,
      });
      blobsUploaded = up.uploaded;
      missingLocalBlobs = up.missingLocal;
    }
    const missingLocalExtra = missingLocalBlobs.length > 0 ? { missingLocalBlobs } : {};

    // Push any local checkpoint tags
    const checkpointTags = await this.repo.git.listTags("checkpoint/*");
    const pushTags = async () => {
      if (checkpointTags.length > 0) {
        await this.repo.git.exec(["push", this.remoteName, "refs/tags/checkpoint/*:refs/tags/checkpoint/*"], {
          allowFailure: true,
        });
      }
    };

    if (remoteCommit === localCommit) {
      await pushTags();
      return {
        remoteName: this.remoteName,
        transportKind: "git",
        branch,
        updated: blobsUploaded > 0,
        localCommit,
        remoteCommit,
        diverged: false,
        blobsUploaded,
        ...missingLocalExtra,
        message: "Already up to date.",
      };
    }

    const canFastForward =
      !remoteCommit || (await this.repo.git.isAncestor(remoteCommit, localCommit));

    if (canFastForward || options?.force) {
      const args = ["push"];
      if (options?.force) args.push("--force");
      args.push(this.remoteName, `refs/heads/${branch}:refs/heads/${branch}`);
      await this.repo.git.exec(args);
      await pushTags();

      return {
        remoteName: this.remoteName,
        transportKind: "git",
        branch,
        updated: true,
        localCommit,
        remoteCommit: localCommit,
        diverged: false,
        blobsUploaded,
        ...missingLocalExtra,
        message: `Pushed ${branch} (${localCommit.slice(0, 7)}) to ${this.remoteName}.`,
      };
    }

    // Check if local is simply behind remote (not diverged)
    const isBehind = await this.repo.git.isAncestor(localCommit, remoteCommit);
    if (isBehind) {
      return {
        remoteName: this.remoteName,
        transportKind: "git",
        branch,
        updated: false,
        localCommit,
        remoteCommit,
        diverged: false,
        blobsUploaded,
        ...missingLocalExtra,
        message: `Local branch "${branch}" is behind ${this.remoteName}/${branch}; run pull first.`,
      };
    }

    // True divergence: auto-fork onto device/<deviceId>/<branch> to prevent data loss
    const autoFork = options?.autoForkOnDiverge !== false;
    if (!autoFork) {
      throw new Error(
        `Branch "${branch}" has diverged from ${this.remoteName}/${branch} (local ${localCommit.slice(0, 7)} vs remote ${remoteCommit.slice(0, 7)}). Pull & merge or allow device branch auto-forking.`,
      );
    }

    const deviceBranch = `device/${config.deviceId}/${branch}`;
    await this.repo.git.exec([
      "push",
      "--force",
      this.remoteName,
      `refs/heads/${branch}:refs/heads/${deviceBranch}`,
    ]);
    await pushTags();

    return {
      remoteName: this.remoteName,
      transportKind: "git",
      branch,
      updated: true,
      localCommit,
      remoteCommit,
      diverged: true,
      deviceBranchCreated: deviceBranch,
      blobsUploaded,
      ...missingLocalExtra,
      message: `Diverged from ${this.remoteName}/${branch}; safely pushed local commits to "${deviceBranch}".`,
    };
  }

  async pull(options?: StorageSyncOptions): Promise<StorageSyncResult> {
    this.repo.ensureInitialized();
    await this.ensureGitRemote();

    const config = this.repo.loadConfig();
    const branch = options?.branch ?? (await this.repo.git.getCurrentBranch()) ?? config.defaultBranch;

    await this.repo.git.exec(["fetch", this.remoteName, "--tags"], { allowFailure: true });
    const remoteTrackingRef = `refs/remotes/${this.remoteName}/${branch}`;
    const remoteCommit = await this.repo.git.resolveRef(remoteTrackingRef);
    const localCommit = await this.repo.git.resolveRef(`refs/heads/${branch}`);

    let blobsDownloaded = 0;
    let missingRemoteBlobs: string[] = [];
    if (this.blobStore) {
      const remoteRefMap = await this.repo.git.listRefs(`refs/remotes/${this.remoteName}`);
      const allRemoteShas = [
        ...(remoteCommit ? [remoteCommit] : []),
        ...Object.values(remoteRefMap),
      ];
      if (allRemoteShas.length > 0) {
        const down = await syncBlobsDownForRefs(this.repo, allRemoteShas, this.blobStore, {
          concurrency: options?.concurrency,
          pacingDelayMs: options?.pacingDelayMs,
        });
        blobsDownloaded = down.downloaded;
        missingRemoteBlobs = down.missingRemote;
      }
    }
    const missingRemoteExtra = missingRemoteBlobs.length > 0 ? { missingRemoteBlobs } : {};

    const autoMerge = options?.autoMerge !== false;
    const mergedRefs: string[] = [];
    let conflictsAutoResolved = 0;

    const buildPullResult = (fields: {
      updated: boolean;
      localCommit: string | null;
      remoteCommit: string | null;
      diverged: boolean;
      message: string;
    }): StorageSyncResult => ({
      remoteName: this.remoteName,
      transportKind: "git",
      branch,
      updated: fields.updated,
      localCommit: fields.localCommit,
      remoteCommit: fields.remoteCommit,
      diverged: fields.diverged,
      merged: mergedRefs.length > 0,
      ...(mergedRefs.length > 0 ? { mergedRefs, conflictsAutoResolved } : {}),
      blobsDownloaded,
      ...missingRemoteExtra,
      message: fields.message,
    });

    const finishWithDeviceFold = async (
      initialHeadCommit: string,
      initialUpdated: boolean,
      initialMessage: string,
    ): Promise<StorageSyncResult> => {
      let headCommit = initialHeadCommit;
      let updated = initialUpdated;

      if (autoMerge) {
        const folded = await autoFoldRemoteDeviceBranches(
          this.repo,
          this.remoteName,
          branch,
          headCommit,
          { concurrency: options?.concurrency },
        );
        if (folded.mergedRefs.length > 0) {
          headCommit = folded.headCommit;
          updated = true;
          mergedRefs.push(...folded.mergedRefs);
          conflictsAutoResolved += folded.conflictsAutoResolved;
        }
      }

      const finalMessage =
        mergedRefs.length > 0
          ? `Auto-merged ${mergedRefs.join(", ")} into "${branch}" (${headCommit.slice(0, 7)})${conflictsAutoResolved > 0 ? `, resolved ${conflictsAutoResolved} conflict(s)` : ""}.`
          : initialMessage;

      return buildPullResult({
        updated,
        localCommit: headCommit,
        remoteCommit,
        diverged: false,
        message: finalMessage,
      });
    };

    if (!remoteCommit) {
      return buildPullResult({
        updated: blobsDownloaded > 0,
        localCommit,
        remoteCommit: null,
        diverged: false,
        message: `Remote branch "${this.remoteName}/${branch}" does not exist yet.`,
      });
    }

    if (!localCommit) {
      await this.repo.git.createBranch(branch, { startPoint: remoteCommit, checkout: true });
      return finishWithDeviceFold(
        remoteCommit,
        true,
        `Created local branch "${branch}" from ${this.remoteName}/${branch}.`,
      );
    }

    if (localCommit === remoteCommit) {
      return finishWithDeviceFold(localCommit, blobsDownloaded > 0, "Already up to date.");
    }

    // Remote is already merged into local (local is ahead)
    if (await this.repo.git.isAncestor(remoteCommit, localCommit)) {
      return finishWithDeviceFold(
        localCommit,
        blobsDownloaded > 0,
        `Local "${branch}" is ahead of ${this.remoteName}/${branch}.`,
      );
    }

    // Local is ancestor of remote -> silent fast-forward!
    if (await this.repo.git.isAncestor(localCommit, remoteCommit)) {
      const currentBranch = await this.repo.git.getCurrentBranch();
      if (currentBranch === branch) {
        await this.repo.git.fastForwardTo(remoteCommit);
      } else {
        await this.repo.git.updateRef(`refs/heads/${branch}`, remoteCommit);
      }
      return finishWithDeviceFold(
        remoteCommit,
        true,
        `Fast-forwarded "${branch}" to ${remoteCommit.slice(0, 7)}.`,
      );
    }

    // Pristine empty device joining an existing remote repository -> safely adopt remote tip
    if (await canSafelyAdoptRemoteHistory(this.repo, localCommit, remoteCommit)) {
      await adoptRemoteBranchTip(this.repo, branch, remoteCommit);
      return finishWithDeviceFold(
        remoteCommit,
        true,
        `Joined remote repository: adopted ${this.remoteName}/${branch} (${remoteCommit.slice(0, 7)}).`,
      );
    }

    // True divergence -> automatically reconcile via structural 3-way merge when enabled
    if (autoMerge) {
      const currentBranch = await this.repo.git.getCurrentBranch();
      if (currentBranch === branch) {
        const remoteLabel = `${this.remoteName}/${branch}`;
        const mergeRes = await reconcileBranches(this.repo, remoteCommit, {
          oursBranch: branch,
          theirsLabel: remoteLabel,
        });
        if (mergeRes.merged && mergeRes.mergeCommit) {
          mergedRefs.push(remoteLabel);
          conflictsAutoResolved += mergeRes.conflictsResolved;
          return finishWithDeviceFold(mergeRes.mergeCommit, true, mergeRes.message);
        }
        if (mergeRes.skippedDirty) {
          return buildPullResult({
            updated: false,
            localCommit,
            remoteCommit,
            diverged: true,
            message: `Local "${branch}" (${localCommit.slice(0, 7)}) and ${remoteLabel} (${remoteCommit.slice(0, 7)}) have diverged (auto-merge skipped: uncommitted changes in repository). Commit changes and run "huma merge ${remoteLabel}".`,
          });
        }
      } else {
        return buildPullResult({
          updated: false,
          localCommit,
          remoteCommit,
          diverged: true,
          message: `Local "${branch}" (${localCommit.slice(0, 7)}) and ${this.remoteName}/${branch} (${remoteCommit.slice(0, 7)}) have diverged (auto-merge skipped: currently on "${currentBranch ?? "detached HEAD"}"). Switch to "${branch}" and run "huma merge ${this.remoteName}/${branch}".`,
        });
      }
    }

    // True divergence -> keep remote tracking ref updated & surface divergence for 3-way merge
    return buildPullResult({
      updated: false,
      localCommit,
      remoteCommit,
      diverged: true,
      message: `Local "${branch}" (${localCommit.slice(0, 7)}) and ${this.remoteName}/${branch} (${remoteCommit.slice(0, 7)}) have diverged; run "huma merge ${this.remoteName}/${branch}".`,
    });
  }

  async fetchBlobsForRef(
    ref: string,
    options?: StorageSyncOptions,
  ): Promise<FetchBlobsForRefResult> {
    this.repo.ensureInitialized();
    if (!this.blobStore) {
      return { downloaded: 0, skippedLocal: 0, missingRemote: [] };
    }
    const resolved = (await this.repo.git.resolveRef(ref)) ?? ref;
    const down = await syncBlobsDown(this.repo, resolved, this.blobStore, {
      concurrency: options?.concurrency,
    });
    return {
      downloaded: down.downloaded,
      skippedLocal: down.skippedLocal,
      missingRemote: down.missingRemote,
    };
  }
}
