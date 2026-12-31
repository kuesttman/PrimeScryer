import type { CatalogFileAnalysis } from "./catalog-source-accounts.ts";
import { catalogSourceReasonKey } from "./catalog-source-error-message.ts";

export function catalogFileError(file: Pick<File, "name" | "size">) {
  if (file.size === 0) return "catalogSources.uploadEmpty";
  if (file.size > 512 * 1024 * 1024)
    return "catalogSources.refusal.fileTooLarge";
  if (!/\.(m3u8?|gz)$/i.test(file.name))
    return "catalogSources.refusal.fileInvalid";
  return null;
}

type UploadOptions = {
  request: XMLHttpRequest;
  file: File;
  url: string;
  token: string | null;
  proof: string | null;
  signal: AbortSignal;
  onProgress: (percent: number) => void;
};

type UploadResult =
  { analysis: CatalogFileAnalysis } | { errorKey: string } | null;

function readResult(
  status: number,
  data: Partial<CatalogFileAnalysis> | null,
): UploadResult {
  if (status === 401) return { errorKey: "error.authenticationRequired" };
  if (status === 403) return { errorKey: "status.permissionDenied" };
  if (status === 408)
    return { errorKey: "catalogSources.refusal.fileUploadInterrupted" };
  if (status === 413)
    return { errorKey: "catalogSources.refusal.fileTooLarge" };
  if (status < 200 || status >= 300 || !data) {
    return {
      errorKey:
        catalogSourceReasonKey(data?.reason) ?? "catalogSources.uploadError",
    };
  }
  // Project only known fields. Never render a raw response or server message.
  const {
    movies,
    episodes,
    rejected,
    live,
    servers,
    serversCapped,
    convertible,
    added,
    removed,
    analysisId,
    reason,
  } = data;
  const count = (n: unknown): n is number =>
    typeof n === "number" && Number.isSafeInteger(n) && n >= 0;
  if (
    !count(movies) ||
    !count(episodes) ||
    !count(rejected) ||
    !count(live) ||
    !count(servers) ||
    typeof serversCapped !== "boolean" ||
    typeof convertible !== "boolean" ||
    ((convertible || reason === null) &&
      (typeof analysisId !== "string" || !analysisId)) ||
    ((added != null || removed != null) && (!count(added) || !count(removed)))
  ) {
    return { errorKey: "catalogSources.uploadError" };
  }
  return {
    analysis: {
      movies,
      episodes,
      rejected,
      live,
      servers,
      serversCapped,
      convertible,
      analysisId: convertible || reason === null ? analysisId! : null,
      ...(count(added) && count(removed) ? { added, removed } : {}),
      reason: typeof reason === "string" ? reason : null,
    },
  };
}

/** XHR exposes upload progress while sending the File directly, without a JS copy. */
export function analyzeCatalogFile({
  request,
  file,
  url,
  token,
  proof,
  signal,
  onProgress,
}: UploadOptions): Promise<UploadResult> {
  return new Promise((resolve) => {
    if (signal.aborted) return resolve(null);
    request.open("POST", url);
    request.responseType = "json";
    request.setRequestHeader("Content-Type", "application/octet-stream");
    if (token) request.setRequestHeader("Authorization", `Bearer ${token}`);
    else if (proof) {
      request.withCredentials = true;
      request.setRequestHeader("x-scryer-web-client", proof);
    }
    request.upload.onprogress = ({ loaded, total }) => {
      if (total && !signal.aborted)
        onProgress(Math.floor((100 * loaded) / total));
    };
    request.upload.onload = () => {
      if (!signal.aborted) onProgress(100);
    };
    request.onload = () =>
      resolve(readResult(request.status, request.response));
    request.onerror = request.ontimeout = () =>
      resolve({ errorKey: "catalogSources.refusal.fileUploadInterrupted" });
    request.onabort = () => resolve(null);
    signal.addEventListener("abort", () => request.abort(), { once: true });
    request.send(file);
  });
}
