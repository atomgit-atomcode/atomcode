interface GitTarget {
  root?: string | null;
  working_dir?: string;
}

/** Whether the panel now looks at another repository. Git writes the root its
 * own way (`C:/x` for the directory `C:\x`), so a root is only compared with a
 * root; `git init` in the same directory is not a move. */
export function repositoryMoved(before: GitTarget, after: GitTarget): boolean {
  return before.root && after.root ? before.root !== after.root : before.working_dir !== after.working_dir;
}
