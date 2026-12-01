import type { HumaRepository } from "@huma/core";

/**
 * Determines whether the local huma repository is still in its pristine, empty
 * post-`huma init` bootstrap state with zero user sessions and no common ancestor
 * with the remote history. Only in this strictly verified case may `pull` safely
 * adopt the remote branch tip instead of treating the independent init commit as a
 * true divergence.
 */
export async function canSafelyAdoptRemoteHistory(
  repo: HumaRepository,
  localCommit: string,
  remoteCommit: string,
): Promise<boolean> {
  // Must have no common ancestor (unrelated histories)
  const base = await repo.git.mergeBase(localCommit, remoteCommit);
  if (base !== null) {
    return false;
  }

  // Working tree must be completely clean
  const st = await repo.git.status();
  if (!st.isClean) {
    return false;
  }

  // Must have zero recorded sessions across all projects
  if (repo.listSessions({ all: true }).length > 0) {
    return false;
  }

  // Must have only the single initial bootstrap commit created by `huma init`
  const entries = await repo.git.log({ limit: 2, ref: localCommit });
  if (entries.length !== 1) {
    return false;
  }

  const onlyCommit = entries[0]!;
  return onlyCommit.subject.startsWith("huma: initialize session repository");
}

export async function adoptRemoteBranchTip(
  repo: HumaRepository,
  branch: string,
  remoteCommit: string,
): Promise<void> {
  const currentBranch = await repo.git.getCurrentBranch();
  if (currentBranch === branch) {
    await repo.git.exec(["reset", "--hard", remoteCommit]);
  } else {
    await repo.git.updateRef(`refs/heads/${branch}`, remoteCommit);
  }
}
