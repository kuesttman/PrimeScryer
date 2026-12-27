/** Limits the server applies to an upload of key files. */
export const DRIVE_MAX_UPLOAD_FILES = 20;
export const DRIVE_MAX_KEY_FILE_BYTES = 64 * 1024;

export type DriveAccount = {
  id: string;
  email: string;
  shortKeyId: string;
  isPrimary: boolean;
  lastTestedAt: string | null;
  lastTestReason: string | null;
};

export type DriveRoot = {
  driveId: string;
  driveName: string;
  folderId: string;
  folderName: string;
};

export type DriveAccountTest = {
  passed: boolean;
  reason: string | null;
  drives: {
    id: string;
    name: string;
    abilities: { read: boolean; deletePermanently: boolean };
  }[];
  moreDrives: boolean;
};

/** A shared drive or a folder, as the folder picker lists it. */
export type DriveEntry = {
  id: string;
  name: string;
  abilities: { read: boolean };
};

export type DriveAccountStatus = "untested" | "ok" | "failed";

export function driveAccountStatus(
  account: Pick<DriveAccount, "lastTestedAt" | "lastTestReason">,
): DriveAccountStatus {
  if (account.lastTestReason) return "failed";
  return account.lastTestedAt ? "ok" : "untested";
}

export type DriveUploadStatus = "ACCEPTED" | "DUPLICATE" | "INVALID";

export type DriveUploadPayload = {
  status: DriveUploadStatus;
  email: string | null;
  reason: string | null;
};

export type DriveUploadRow = DriveUploadPayload & { fileName: string };

type KeyFileSource = {
  name: string;
  size: number;
  text: () => Promise<string>;
};

export type DriveUploadOutcome =
  | { kind: "done"; rows: DriveUploadRow[] }
  | { kind: "refused"; reason: string }
  | { kind: "failed"; error: unknown };

/**
 * Sends key files and answers one row per file, in the order chosen. The text
 * of a key lives only for the length of this call: it goes to `send` and is
 * never part of the answer.
 */
export async function uploadDriveKeys(
  files: readonly KeyFileSource[],
  send: (texts: string[]) => Promise<DriveUploadPayload[]>,
): Promise<DriveUploadOutcome> {
  if (files.length > DRIVE_MAX_UPLOAD_FILES) {
    return { kind: "refused", reason: "DRIVE_UPLOAD_TOO_MANY_FILES" };
  }
  try {
    const fits = (file: KeyFileSource) => file.size <= DRIVE_MAX_KEY_FILE_BYTES;
    const texts = await Promise.all(
      files.filter(fits).map((file) => file.text()),
    );
    const answers = texts.length > 0 ? await send(texts) : [];
    let next = 0;
    const rows = files.map((file): DriveUploadRow => {
      const answer = fits(file) ? answers[next++] : undefined;
      return {
        fileName: file.name,
        status: answer?.status ?? "INVALID",
        email: answer?.email ?? null,
        reason: answer
          ? answer.reason
          : fits(file)
            ? null
            : "DRIVE_KEY_FILE_TOO_LARGE",
      };
    });
    return { kind: "done", rows };
  } catch (error) {
    return { kind: "failed", error };
  }
}

/** The items shown plus those of a further page, without repeating any. */
export function appendDrivePage<T extends { id: string }>(
  shown: readonly T[],
  page: readonly T[],
): T[] {
  const known = new Set(shown.map((item) => item.id));
  return [...shown, ...page.filter((item) => !known.has(item.id))];
}
