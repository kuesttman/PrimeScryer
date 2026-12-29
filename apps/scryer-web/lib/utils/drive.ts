/** Limits the server applies to an upload of key files. */
export const DRIVE_MAX_UPLOAD_FILES = 20;
export const DRIVE_MAX_KEY_FILE_BYTES = 64 * 1024;

export type DriveAccount = {
  id: string;
  kind: "SERVICE_ACCOUNT" | "OAUTH_USER";
  email: string;
  shortKeyId: string;
  isPrimary: boolean;
  writeEnabled: boolean;
  writeRevision: number;
  lastTestedAt: string | null;
  lastTestReason: string | null;
};

export type DriveOAuthStart = { flowId: string; authorizationUrl: string };

export type DriveRootDiagnostic = {
  driveId: string;
  driveName: string;
  folderName: string;
  capabilities: {
    canAddChildren: boolean;
    canMoveChildrenWithinDrive: boolean;
    canMoveChildrenOutOfDrive: boolean;
    canRename: boolean;
    canCopy: boolean;
    canDelete: boolean | null;
    warnings: string[];
  } | null;
  reason: string | null;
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
    abilities: { deletePermanently: boolean };
  }[];
  moreDrives: boolean;
};

/** A shared drive or a folder, as the folder picker lists it. */
export type DriveEntry = {
  id: string;
  name: string;
  abilities: { read: boolean };
};

export type DriveAccountStatus = "untested" | "ok" | "failed" | "revoked";

export function driveAccountStatus(
  account: Pick<DriveAccount, "lastTestedAt" | "lastTestReason">,
): DriveAccountStatus {
  if (account.lastTestReason === "DRIVE_OAUTH_REVOKED") return "revoked";
  if (account.lastTestReason) return "failed";
  return account.lastTestedAt ? "ok" : "untested";
}

/** Google client input stays in one sensitive API field. */
export function driveOAuthClientInput(
  json: string,
  id: string,
  secret: string,
): string {
  if (json.trim()) return json;
  const client_id = id.trim();
  const client_secret = secret.trim();
  return client_id && client_secret
    ? JSON.stringify({ client_id, client_secret })
    : "";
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
  | { kind: "unreadable"; fileName: string }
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
  const fits = (file: KeyFileSource) => file.size <= DRIVE_MAX_KEY_FILE_BYTES;
  const sent = files.filter(fits);
  let unreadable = "";
  let texts: string[];
  try {
    // The first file that fails ends the wait for the others.
    texts = await Promise.all(
      sent.map(async (file) => {
        try {
          return await file.text();
        } catch (error) {
          unreadable ||= file.name;
          throw error;
        }
      }),
    );
  } catch {
    return { kind: "unreadable", fileName: unreadable };
  }
  try {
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
  const byId = new Map<string, T>();
  for (const item of [...shown, ...page]) {
    if (!byId.has(item.id)) byId.set(item.id, item);
  }
  return [...byId.values()];
}

/**
 * Runs a mutation to its end. It failed when it rejects, answers an error or
 * answers nothing true under `field`.
 */
export async function settleDriveAction<T>(
  run: () => PromiseLike<{
    data?: Partial<Record<string, T>> | null;
    error?: unknown;
  }>,
  field: string,
): Promise<{ ok: true; value: T } | { ok: false; error: unknown }> {
  try {
    const result = await run();
    const value = result.data?.[field];
    return !result.error && value
      ? { ok: true, value }
      : { ok: false, error: result.error };
  } catch (error) {
    return { ok: false, error };
  }
}

/**
 * A mutation, then the read of what it changed. The mark covers the mutation
 * alone: nothing stays locked while the read is pending or after it fails.
 * `mutate` answers whether there is anything to read again.
 */
export async function runThenReload(
  mark: (running: boolean) => void,
  mutate: () => Promise<boolean>,
  reload: () => Promise<void>,
): Promise<void> {
  mark(true);
  let changed: boolean;
  try {
    changed = await mutate();
  } finally {
    mark(false);
  }
  if (changed) await reload();
}

export type DriveLoad<T> = {
  loading: boolean;
  data: T | null;
  failed: boolean;
  error: unknown;
  denied: boolean;
};

/**
 * The screen after a read answered. A refused permission drops what was
 * shown; any other failure keeps it.
 */
export function driveLoadAnswered<T>(
  current: DriveLoad<T>,
  result: { data?: T | null; error?: unknown },
  denied: boolean,
): DriveLoad<T> {
  const failed = denied || !!result.error || !result.data;
  return {
    loading: false,
    data: denied ? null : failed ? current.data : (result.data ?? null),
    failed,
    error: failed ? result.error : null,
    denied,
  };
}

/**
 * One run at a time. Asks made while it runs add a single further run, even
 * when that run fails, so the last thing read is never older than the last
 * ask. Every caller waits for it and gets its outcome.
 */
export function createCoalescedRun(
  run: () => Promise<void>,
): () => Promise<void> {
  let running: Promise<void> | null = null;
  let again = false;
  const drain = async () => {
    try {
      let last: PromiseSettledResult<void>;
      do {
        again = false;
        [last] = await Promise.allSettled([run()]);
      } while (again);
      if (last.status === "rejected") throw last.reason;
    } finally {
      running = null;
    }
  };
  return () => {
    if (running) {
      again = true;
      return running;
    }
    running = drain();
    return running;
  };
}

/** The pages read so far of one place in Drive. */
export type DriveListing = {
  items: DriveEntry[];
  nextPageToken: string | null;
  /** The page last asked for, which a retry asks again. */
  askedToken: string | null;
  loading: boolean;
  failed: boolean;
  error: unknown;
};

export function driveListingAsked(
  current: DriveListing | null,
  pageToken: string | null,
): DriveListing {
  return {
    items: pageToken ? (current?.items ?? []) : [],
    nextPageToken: pageToken ? (current?.nextPageToken ?? null) : null,
    askedToken: pageToken,
    loading: true,
    failed: false,
    error: null,
  };
}

export function driveListingAnswered(
  current: DriveListing,
  page: { items: DriveEntry[]; nextPageToken: string | null } | null,
  error?: unknown,
): DriveListing {
  if (!page) return { ...current, loading: false, failed: true, error };
  return {
    ...current,
    items: appendDrivePage(current.items, page.items),
    nextPageToken: page.nextPageToken,
    loading: false,
  };
}
