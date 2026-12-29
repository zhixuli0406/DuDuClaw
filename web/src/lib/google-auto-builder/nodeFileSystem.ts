/**
 * Node.js filesystem adapter for Zero-Exposure `client_secret_*.json` capture.
 *
 * Kept in a dedicated module so browser-only bundles never statically import
 * `node:*` built-ins, while desktop sidecars and Vitest suites exercise real
 * POSIX `0700` directories, `lstat` symlink guards, `O_NOFOLLOW` overwrites,
 * and `unlink`.
 */

import { randomBytes } from 'node:crypto';
import { constants as fsConstants } from 'node:fs';
import { chmod, lstat, mkdtemp, open, readdir, readFile, rm, unlink } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import type { CaptureFileSystemPort, FileStatResult } from './zeroExposureCapture';

export interface IsolatedDownloadDirHandle {
  readonly dirPath: string;
  readonly cleanup: () => Promise<void>;
}

/**
 * Creates an isolated temporary directory with strict `0700` permissions.
 */
export async function createIsolatedDownloadDir(
  prefix = 'duduclaw-google-oauth-',
): Promise<IsolatedDownloadDirHandle> {
  const dirPath = await mkdtemp(join(tmpdir(), prefix));
  await chmod(dirPath, 0o700);
  const stat = await lstat(dirPath);
  if (stat.isSymbolicLink() || !stat.isDirectory()) {
    await rm(dirPath, { recursive: true, force: true });
    throw new Error('Failed to create non-symlink isolated download directory.');
  }
  return {
    dirPath,
    cleanup: async () => {
      await rm(dirPath, { recursive: true, force: true });
    },
  };
}

/**
 * Overwrites a regular file in-place with random bytes then zero bytes,
 * flushes to disk, and unlinks it.
 *
 * Security invariant: checks `lstat` first and opens with `O_NOFOLLOW` so a
 * symlink target is NEVER opened or overwritten.
 */
export async function secureOverwriteAndUnlinkFile(filePath: string): Promise<void> {
  let stat;
  try {
    stat = await lstat(filePath);
  } catch (err) {
    if ((err as NodeJS.ErrnoException)?.code === 'ENOENT') {
      return;
    }
    throw err;
  }

  if (stat.isSymbolicLink()) {
    // Never touch the symlink target; do not write through symlinks.
    return;
  }

  if (!stat.isFile()) {
    return;
  }

  const size = Math.max(stat.size, 0);
  if (size > 0) {
    const flags =
      fsConstants.O_WRONLY |
      (typeof fsConstants.O_NOFOLLOW === 'number' ? fsConstants.O_NOFOLLOW : 0);
    const handle = await open(filePath, flags);
    try {
      const noise = randomBytes(size);
      await handle.write(noise, 0, size, 0);
      await handle.sync();
      noise.fill(0);
      await handle.write(noise, 0, size, 0);
      await handle.sync();
    } finally {
      await handle.close();
    }
  }

  await unlink(filePath);
}

export function createNodeCaptureFileSystem(): CaptureFileSystemPort {
  return {
    joinPath: (dir, filename) => join(dir, filename),
    readdir: async (dir) => readdir(dir),
    lstat: async (targetPath): Promise<FileStatResult> => {
      const stat = await lstat(targetPath);
      return {
        isFile: stat.isFile(),
        isDirectory: stat.isDirectory(),
        isSymbolicLink: stat.isSymbolicLink(),
        size: stat.size,
        mode: stat.mode,
      };
    },
    readFile: async (filePath) => new Uint8Array(await readFile(filePath)),
    secureOverwriteAndUnlink: secureOverwriteAndUnlinkFile,
  };
}
