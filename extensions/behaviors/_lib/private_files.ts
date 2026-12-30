import { join } from "node:path";

export type PrivateDirectory = {
  path: string;
  uid: number;
  label: string;
};

export async function ensurePrivateDirectory(
  directory: string,
  label: string,
): Promise<PrivateDirectory> {
  try {
    await Deno.mkdir(directory, { mode: 0o700 });
  } catch (error) {
    if (!(error instanceof Deno.errors.AlreadyExists)) throw error;
  }
  const info = await Deno.lstat(directory);
  if (
    !info.isDirectory || info.uid === null || info.mode === null ||
    (info.mode & 0o777) !== 0o700
  ) {
    throw new Error(`${label} directory must be private and owned locally`);
  }
  return { path: directory, uid: info.uid, label };
}

/** Publish complete bytes without replacing an existing file. Verify either winner. */
export async function publishReadOnlyFile(
  parent: PrivateDirectory,
  path: string,
  bytes: Uint8Array,
  verify: () => Promise<void>,
) {
  const { path: directory, uid, label } = parent;
  const temporary = join(directory, `.publishing-${crypto.randomUUID()}`);
  const file = await Deno.open(temporary, {
    write: true,
    createNew: true,
    mode: 0o600,
  });
  try {
    try {
      // A newly created file is owned by this process's effective user. Compare
      // that owner before writing any bytes (no extra sys permission).
      if ((await file.stat()).uid !== uid) {
        throw new Error(`${label} directory must be owned locally`);
      }
      let offset = 0;
      while (offset < bytes.length) {
        offset += await file.write(bytes.subarray(offset));
      }
      await Deno.chmod(temporary, 0o400);
      await file.sync();
    } finally {
      file.close();
    }
    try {
      // Hard-link publication is atomic and fails if the final name exists.
      await Deno.link(temporary, path);
    } catch (error) {
      if (!(error instanceof Deno.errors.AlreadyExists)) throw error;
    }
    const publishedDirectory = await Deno.open(directory, { read: true });
    try {
      await publishedDirectory.sync();
    } finally {
      publishedDirectory.close();
    }
    await verify();
  } finally {
    await Deno.remove(temporary);
  }
}
