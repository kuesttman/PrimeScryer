import { Client, fetchExchange } from "@urql/core";
import {
  useCallback,
  useEffect,
  useEffectEvent,
  useRef,
  useState,
} from "react";
import { getGraphqlLanguage, scryerFetch } from "@/lib/graphql/urql-client";
import { getRuntimeGraphqlUrl } from "@/lib/runtime-config";
import { getAuthToken } from "@/lib/hooks/use-auth";
import * as api from "@/lib/graphql/telegram";
import {
  channelPage,
  departuresEnded,
  errorKey,
  shouldPoll,
  type Channel,
  type ChannelOption,
  type FileCounts,
  type FileFilters,
  type TelegramFile,
  type Counts,
  type Cursor,
  type Filters,
  type Library,
  type TelegramStatus,
} from "@/lib/utils/telegram";

// Like the MFA client, bypass the shared document cache entirely. A QR
// challenge belongs only to this mounted settings page.
function createTelegramClient() {
  return new Client({
    url: getRuntimeGraphqlUrl(),
    preferGetMethod: false,
    requestPolicy: "network-only",
    exchanges: [fetchExchange],
    fetch: scryerFetch,
    fetchOptions: () => {
      const token = getAuthToken();
      const headers: Record<string, string> = {
        "x-scryer-language": getGraphqlLanguage(),
      };
      if (token) headers.authorization = "Bearer " + token;
      return { headers, cache: "no-store" };
    },
  });
}

async function read<T>(
  client: Client,
  query: string,
  variables: Record<string, unknown> = {},
) {
  const result = await client.query<T>(query, variables).toPromise();
  if (result.error || !result.data) throw result.error;
  return result.data;
}

export type RunAction = (
  mutation: string,
  variables?: Record<string, unknown>,
) => Promise<void>;

export function useTelegram(
  canManageSystemSettings: boolean,
  canManageCatalogSettings: boolean,
) {
  const [client] = useState(createTelegramClient);
  const [visible, setVisible] = useState(
    () => typeof document !== "undefined" && !document.hidden,
  );
  const [status, setStatus] = useState<TelegramStatus>();
  const [tab, setTab] = useState(
    canManageSystemSettings ? "connection" : "channels",
  );
  const [pending, setPending] = useState<"inventory" | "status" | null>(null);
  const busy = pending !== null;
  const changingStatus = pending === "status";
  const [readError, setReadError] = useState<string>();
  const [actionError, setActionError] = useState<string>();
  const [refresh, setRefresh] = useState(0);
  const [inventoryVersion, setInventoryVersion] = useState(0);

  useEffect(() => {
    const change = () => setVisible(!document.hidden);
    document.addEventListener("visibilitychange", change);
    return () => document.removeEventListener("visibilitychange", change);
  }, []);

  const acceptStatus = useEffectEvent((result: TelegramStatus) => {
    if (
      result.telegramConnection.connected &&
      status?.telegramConnection.connected === false
    ) {
      setTab("channels");
      setActionError(undefined);
    } else if (canManageSystemSettings && !result.telegramConnection.connected)
      setTab("connection");
    if (departuresEnded(status?.telegramDepartures, result.telegramDepartures))
      setInventoryVersion((v) => v + 1);
    setStatus(result);
    setReadError(undefined);
  });
  const stillActive = useEffectEvent(
    () =>
      status &&
      shouldPoll(
        status.telegramLogin?.phase ?? "IDLE",
        status.telegramDiscovery.running ||
          !!status.telegramDepartures?.running,
        !document.hidden,
      ),
  );
  useEffect(() => {
    if (!canManageCatalogSettings || !visible || changingStatus) return;
    let stale = false;
    let timer: ReturnType<typeof setTimeout>;
    async function update() {
      if (document.hidden) return;
      try {
        const result = await read<TelegramStatus>(client, api.statusQuery, {
          canManageSystemSettings,
        });
        if (stale) return;
        const { telegramDiscovery: discovery, telegramLogin: login } = result;
        acceptStatus(result);
        if (
          shouldPoll(
            login?.phase ?? "IDLE",
            discovery.running || !!result.telegramDepartures?.running,
            !document.hidden,
          )
        )
          timer = setTimeout(update, 2000);
      } catch (err) {
        if (stale) return;
        setReadError(errorKey(err));
        if (stillActive()) timer = setTimeout(update, 2000);
      }
    }
    void update();
    return () => {
      stale = true;
      clearTimeout(timer);
    };
  }, [
    client,
    visible,
    changingStatus,
    refresh,
    canManageSystemSettings,
    canManageCatalogSettings,
  ]);

  const run: RunAction = async (mutation, variables = {}) => {
    if (busy) return;
    if (
      mutation === api.credentialsMutation &&
      Number(variables.apiId) > 2147483647
    ) {
      setActionError("telegram.refusal.invalidCredentials");
      return;
    }
    const inventory = [
      api.enableMutation,
      api.suggestionsMutation,
      api.libraryMutation,
    ].includes(mutation);
    setPending(inventory ? "inventory" : "status");
    setActionError(undefined);
    try {
      const result = await client.mutation(mutation, variables).toPromise();
      if (result.error) throw result.error;
      if (inventory) setInventoryVersion((v) => v + 1);
    } catch (err) {
      setActionError(errorKey(err));
    } finally {
      setPending(null);
    }
  };

  return {
    status,
    client,
    visible,
    tab,
    setTab,
    run,
    busy,
    readError,
    actionError,
    inventoryVersion,
    retry: useCallback(() => setRefresh((v) => v + 1), []),
  };
}

// The key identifies what is displayed. A new loader refreshes the same
// selection without unmounting controls, even if the read needs a retry.
function useRead<T>(
  visible: boolean,
  key: string,
  load: () => Promise<T>,
  refreshOnShow = false,
) {
  const wasVisible = useRef(visible);
  const inFlight = useRef(false);
  const [result, setResult] = useState<{
    key: string;
    load?: () => Promise<T>;
    data?: T;
    error?: string;
  }>();

  const data = result?.key === key ? result.data : undefined;
  useEffect(() => {
    const restored = refreshOnShow && !wasVisible.current;
    wasVisible.current = visible;
    if (
      !visible ||
      document.hidden ||
      (!restored && result?.key === key && result.load === load)
    )
      return;
    let stale = false;
    inFlight.current = true;
    void load().then(
      (data) => {
        if (stale) return;
        inFlight.current = false;
        setResult({ key, load, data });
      },
      (err) => {
        if (stale) return;
        inFlight.current = false;
        setResult({ key, load, data, error: errorKey(err) });
      },
    );
    return () => {
      stale = true;
      inFlight.current = false;
    };
  }, [visible, key, load, result, data, refreshOnShow]);
  return {
    data,
    error: result?.key === key ? result.error : undefined,
    // A late mutation or a repeated click must not invalidate a different
    // page or restart the load already in flight.
    retry: useCallback(() => {
      if (inFlight.current) return;
      setResult((current) =>
        current?.key === key && current.load === load
          ? { key, data: current.data }
          : current,
      );
    }, [key, load]),
  };
}

export function useInventory(
  client: Client,
  visible: boolean,
  discovery: TelegramStatus["telegramDiscovery"],
  version: number,
  filters: Filters,
  cursor: Cursor | null,
  pageNumber: number,
  refreshStatus?: () => void,
) {
  const { kind, search } = filters;
  const { running, processed } = discovery;
  const countKey = JSON.stringify([kind, search]);
  const loadCounts = useCallback(async () => {
    const result = await read<{ telegramChannelCounts: Counts }>(
      client,
      api.countsQuery,
      { kind, search },
    );
    return {
      counts: result.telegramChannelCounts,
      running,
      processed,
      version,
    };
  }, [client, kind, search, running, processed, version]);
  const totals = useRead(visible, countKey, loadCounts);
  const snapshot = totals.data;

  const loadPage = useCallback(async () => {
    if (!snapshot) return;
    const page = await channelPage(
      filters,
      cursor,
      async (request) => {
        if (document.hidden) throw new Error();
        const result = await read<{ telegramChannels: Channel[] }>(
          client,
          api.channelsQuery,
          request,
        );
        return result.telegramChannels;
      },
      snapshot.counts,
    );
    return { page, version: snapshot.version, pageNumber };
  }, [client, filters, cursor, pageNumber, snapshot]);
  const page = useRead(
    visible && snapshot?.version === version,
    // A cursor change refreshes the current selection. Only a different
    // filter makes the previous rows irrelevant.
    JSON.stringify(filters),
    loadPage,
    true,
  );
  const refreshPage = page.retry;
  // A history read can hit a Telegram pause at any time, and only the status
  // carries its deadline. Discovery polling does not run during these reads.
  useEffect(() => {
    if (
      page.data?.page.rows.some(
        ({ history }) =>
          history?.reading || history?.stopReason === "TELEGRAM_FLOOD_WAIT",
      )
    )
      refreshStatus?.();
  }, [page.data, refreshStatus]);
  useEffect(() => {
    if (
      !visible ||
      page.error ||
      !page.data?.page.rows.some((row) => row.history?.reading)
    )
      return;
    const timer = setTimeout(() => {
      if (!document.hidden) refreshPage();
    }, 5000);
    return () => clearTimeout(timer);
  }, [visible, page.data, page.error, refreshPage]);
  const loadLibraries = useCallback(async () => {
    const result = await read<{ libraries: Library[] }>(
      client,
      api.librariesQuery,
    );
    return result.libraries;
  }, [client]);
  const libraries = useRead(
    visible && !!page.data?.page.rows.length && !page.error,
    "libraries",
    loadLibraries,
  );
  const failure = [totals, page, libraries].find((r) => r.error);
  return {
    refreshPage,
    counts: snapshot?.counts,
    page: page.data?.page,
    pageNumber: page.data?.pageNumber,
    refreshing:
      !!page.data &&
      (page.data.version !== version || page.data.pageNumber !== pageNumber),
    libraries: libraries.data,
    failure,
  };
}

export const FILE_PAGE_SIZE = 50;
export const CHANNEL_OPTION_PAGE_SIZE = 20;

export function useTelegramFiles(
  client: Client,
  visible: boolean,
  { channelId, kind, situation, search }: FileFilters,
  offset: number,
) {
  const loadCounts = useCallback(async () => {
    const result = await read<{ telegramFileCounts: FileCounts }>(
      client,
      api.fileCountsQuery,
      { channelId, kind, search },
    );
    return result.telegramFileCounts;
  }, [client, channelId, kind, search]);
  const counts = useRead(
    visible,
    JSON.stringify([channelId, kind, search]),
    loadCounts,
    true,
  );
  const loadRows = useCallback(async () => {
    const result = await read<{ telegramFiles: TelegramFile[] }>(
      client,
      api.filesQuery,
      {
        channelId,
        kind,
        situation,
        search,
        offset,
        limit: FILE_PAGE_SIZE,
      },
    );
    return result.telegramFiles;
  }, [client, channelId, kind, situation, search, offset]);
  const rows = useRead(
    visible,
    JSON.stringify([channelId, kind, search, situation, offset]),
    loadRows,
    true,
  );
  return { counts, rows };
}

export function useChannelOptions(
  client: Client,
  visible: boolean,
  search: string | undefined,
  offset: number,
) {
  const load = useCallback(async () => {
    const result = await read<{ telegramChannels: ChannelOption[] }>(
      client,
      api.channelOptionsQuery,
      { search, offset, limit: CHANNEL_OPTION_PAGE_SIZE + 1 },
    );
    return result.telegramChannels;
  }, [client, search, offset]);
  return useRead(visible, JSON.stringify([search, offset]), load);
}
