import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import * as jsx from "react/jsx-runtime";
import test from "node:test";
import { setImmediate } from "node:timers/promises";
import ts from "typescript";
import * as api from "../graphql/telegram.ts";
import * as telegram from "../utils/telegram.ts";
import type { useInventory } from "./use-telegram.ts";

type Connection =
  typeof import("../../components/views/settings/telegram/connection");
const discovery = {
  running: false,
  processed: 0,
  waitUntil: null,
  error: null,
};

// Drive one render at a time so assertions can inspect both halves of a refresh.
function fixture(overrides: Record<string, unknown> = {}) {
  let index = 0;
  const state: unknown[] = [];
  const deps: unknown[][] = [];
  const cleanup: (void | (() => void))[] = [];
  function changed(i: number, next: unknown[]) {
    const prev = deps[i];
    deps[i] = next;
    return !prev || next.some((v, j) => v !== prev[j]);
  }
  const react = {
    useMemo: (create: () => unknown) => create(),
    useRef(initial: unknown) {
      const i = index++;
      return (state[i] ??= { current: initial });
    },
    useState(initial: unknown) {
      const i = index++;
      if (!(i in state)) state[i] = initial;
      return [
        state[i],
        (value: unknown) => {
          state[i] = typeof value === "function" ? value(state[i]) : value;
        },
      ];
    },
    useCallback(fn: unknown, next: unknown[]) {
      const i = index++;
      if (changed(i, next)) state[i] = fn;
      return state[i];
    },
    useEffect(effect: () => void | (() => void), next: unknown[]) {
      const i = index++;
      if (changed(i, next)) {
        cleanup[i]?.();
        cleanup[i] = effect();
      }
    },
  };
  const modules: Record<string, unknown> = {
    react,
    "@/lib/graphql/telegram": api,
    "@/lib/utils/telegram": telegram,
    "react/jsx-runtime": jsx,
    "@/lib/context/translate-context": {
      useTranslate: () => (key: string) => key,
    },
  };
  function load<T>(file: string) {
    const js = ts.transpileModule(
      readFileSync(new URL(file, import.meta.url), "utf8"),
      {
        fileName: file,
        compilerOptions: {
          module: ts.ModuleKind.CommonJS,
          target: ts.ScriptTarget.ESNext,
          jsx: ts.JsxEmit.ReactJSX,
        },
      },
    );
    const exports = {} as T;
    new Function("require", "exports", "document", js.outputText)(
      (id: string) => overrides[id] ?? modules[id] ?? {},
      exports,
      { hidden: false },
    );
    return exports;
  }
  return {
    load,
    reset: () => {
      index = 0;
    },
  };
}

function inventoryFixture() {
  const { load, reset } = fixture();
  const hooks = load<{ useInventory: typeof useInventory }>(
    "./use-telegram.ts",
  );
  const pending = new Map<string, (response: object) => void>();
  const duplicates: string[] = [];
  const client = {
    query(query: string) {
      return {
        toPromise: () =>
          new Promise((resolve) => {
            // Collected here because the hook would swallow a thrown assertion.
            if (pending.has(query)) duplicates.push(query);
            pending.set(query, resolve);
          }),
      };
    },
  } as unknown as Parameters<typeof useInventory>[0];
  const filters = {};
  return {
    duplicates,
    pending,
    render(
      version: number,
      filter: telegram.Filters = filters,
      cursor: telegram.Cursor | null = null,
      visible = true,
      refreshStatus?: () => void,
    ) {
      reset();
      return hooks.useInventory(
        client,
        visible,
        discovery,
        version,
        filter,
        cursor,
        cursor ? 2 : 1,
        refreshStatus,
      );
    },
    async respond(query: string, data: object | null) {
      const resolve = pending.get(query);
      assert.ok(resolve, query);
      pending.delete(query);
      resolve({ data });
      await setImmediate();
    },
  };
}

test("inventory keeps the same counts and page until the mutation refresh replaces them", async () => {
  const { duplicates, render, respond } = inventoryFixture();
  const counts = {
    total: 1,
    suggested: 1,
    maybe: 0,
    none: 0,
    absent: 0,
    enabled: 0,
  };
  const row = { id: "1", level: "SUGGESTED", enabled: false };
  render(0);
  await respond(api.countsQuery, { telegramChannelCounts: counts });
  render(0);
  await respond(api.channelsQuery, { telegramChannels: [row] });
  const initial = render(0);
  await respond(api.librariesQuery, { libraries: [] });
  assert.deepEqual(initial.page?.rows, [row]);
  const refreshing = render(1);
  assert.equal(refreshing.counts, counts);
  assert.equal(refreshing.page, initial.page);
  assert.equal(refreshing.refreshing, true);
  await respond(api.countsQuery, {
    telegramChannelCounts: { ...counts, enabled: 1 },
  });
  const loadingRows = render(1);
  assert.equal(loadingRows.page, initial.page);
  assert.equal(loadingRows.refreshing, true);
  await respond(api.channelsQuery, null);
  const failed = render(1);
  assert.equal(failed.page, initial.page);
  assert.equal(failed.refreshing, true);
  assert.ok(failed.failure);
  failed.failure.retry();
  assert.equal(render(1).page, initial.page);
  await respond(api.channelsQuery, {
    telegramChannels: [{ ...row, enabled: true }],
  });
  const updated = render(1);
  assert.equal(updated.refreshing, false);
  assert.equal(updated.counts?.enabled, 1);
  assert.equal(updated.page?.rows[0].enabled, true);
  assert.deepEqual(duplicates, []);
  assert.equal(render(1, { enabled: false }).page, undefined);
  const changed = render(1, { search: "other" });
  assert.equal(changed.counts, undefined);
  assert.equal(changed.page, undefined);
});

test("a page with a read in progress or paused refreshes the wait deadline once", async () => {
  const { render, respond } = inventoryFixture();
  let refreshes = 0;
  const refreshStatus = () => void refreshes++;
  const show = (version: number) =>
    render(version, undefined, null, true, refreshStatus);
  const counts = { total: 1, suggested: 1, maybe: 0, none: 0 };
  const states = [
    [{ reading: false, stopReason: null }, 0],
    [{ reading: false, stopReason: "TELEGRAM_FLOOD_WAIT" }, 1],
    [{ reading: false, stopReason: "TELEGRAM_TIMEOUT" }, 1],
  ] as const;
  for (const [version, [history, expected]] of states.entries()) {
    show(version);
    await respond(api.countsQuery, { telegramChannelCounts: counts });
    show(version);
    await respond(api.channelsQuery, {
      telegramChannels: [{ id: "1", history }],
    });
    show(version);
    show(version);
    assert.equal(refreshes, expected);
  }
});

test("pending revocation replaces login and only confirms forget after an explicit choice", async () => {
  const { load, reset } = fixture();
  const view = load<Connection>(
    "../../components/views/settings/telegram/connection.tsx",
  );
  const calls: unknown[] = [];
  function render() {
    reset();
    const tree = view.TelegramConnection({
      status: {
        telegramConnection: {
          connected: false,
          configured: true,
          revocationPending: true,
          lastError: null,
          publicName: null,
        },
        telegramLogin: {
          phase: "IDLE",
          qrUrl: null,
          qrExpiresAt: null,
          expiresAt: null,
        },
        telegramDiscovery: discovery,
      },
      now: 0,
      waiting: false,
      busy: false,
      run: async (mutation, variables) => {
        calls.push([mutation, variables]);
      },
    });
    type Control = {
      children?: unknown;
      open?: boolean;
      onClick?: () => void;
      onConfirm?: () => Promise<void>;
      onCancel?: () => void;
      description?: string;
    };
    const controls = new Map<string, Control>();
    function collect(node: unknown) {
      if (Array.isArray(node)) return node.forEach(collect);
      if (!node || typeof node !== "object" || !("props" in node)) return;
      const props = node.props as Control;
      if (props.onClick) controls.set(String(props.children), props);
      if (props.open) controls.set("dialog", props);
      collect(props.children);
    }
    collect(tree);
    return controls;
  }
  const initial = render();
  assert.ok(initial.has("telegram.retryLogout"));
  assert.ok(initial.has("telegram.forget"));
  assert.ok(!initial.has("telegram.showQr"));
  initial.get("telegram.retryLogout")!.onClick!();
  assert.deepEqual(calls, [[api.logoutMutation, { forget: false }]]);
  initial.get("telegram.forget")!.onClick!();
  const dialog = render().get("dialog")!;
  assert.equal(dialog.description, "telegram.confirmForget");
  dialog.onCancel!();
  assert.equal(render().has("dialog"), false);
  assert.equal(calls.length, 1);
  render().get("telegram.forget")!.onClick!();
  await render().get("dialog")!.onConfirm!();
  assert.deepEqual(calls[1], [api.logoutMutation, { forget: true }]);
});

test("navigation keeps the displayed page through loading and retry in both directions", async () => {
  const { render, respond } = inventoryFixture();
  const cursor = { level: "SUGGESTED", offset: 50 } as const;
  const filters = {};
  render(0, filters);
  await respond(api.countsQuery, {
    telegramChannelCounts: {
      total: 51,
      suggested: 51,
      maybe: 0,
      none: 0,
      absent: 0,
      enabled: 0,
    },
  });
  render(0, filters);
  const firstRows = Array.from({ length: 50 }, (_, id) => ({ id: String(id) }));
  await respond(api.channelsQuery, { telegramChannels: firstRows });
  const first = render(0, filters);
  await respond(api.librariesQuery, { libraries: [] });
  assert.deepEqual(first.page?.next, cursor);
  const loading = render(0, filters, cursor);
  assert.equal(loading.page, first.page);
  assert.equal(loading.refreshing, true);
  assert.equal(loading.pageNumber, 1);
  await respond(api.channelsQuery, null);
  const failed = render(0, filters, cursor);
  assert.equal(failed.page, first.page);
  assert.ok(failed.failure);
  failed.failure.retry();
  assert.equal(render(0, filters, cursor).page, first.page);
  await respond(api.channelsQuery, { telegramChannels: [{ id: "50" }] });
  const second = render(0, filters, cursor);
  assert.equal(second.page?.rows[0].id, "50");
  assert.equal(second.refreshing, false);
  assert.equal(second.pageNumber, 2);
  assert.equal(render(0, filters).page, second.page);
  await respond(api.channelsQuery, { telegramChannels: firstRows });
  assert.deepEqual(render(0, filters).page, first.page);
});

test("the files tab follows catalog access independently of system settings", () => {
  for (const access of [false, true]) {
    const { load } = fixture({
      "@/lib/hooks/use-telegram": {
        useTelegram: () => ({
          tab: "files",
          status: {
            telegramDiscovery: discovery,
            telegramConnection: { connected: true, revocationPending: false },
          },
        }),
      },
      "@/components/views/settings/telegram/files": {
        TelegramFiles: "files-panel",
      },
    });
    const { SettingsTelegramContainer } = load<
      typeof import("../../components/containers/settings/settings-telegram-container")
    >("../../components/containers/settings/settings-telegram-container.tsx");
    const tree = SettingsTelegramContainer({
      canManageSystemSettings: false,
      canManageCatalogSettings: access,
      uiLanguage: "en",
    });
    let disabled: boolean | undefined;
    let mounted = false;
    function visit(node: unknown) {
      if (Array.isArray(node)) return node.forEach(visit);
      if (!node || typeof node !== "object" || !("props" in node)) return;
      if ("type" in node && node.type === "files-panel") mounted = true;
      const props = node.props as { children?: unknown; disabled?: boolean };
      if (props.children === "telegram.files") disabled = props.disabled;
      visit(props.children);
    }
    visit(tree);
    assert.equal(disabled, !access);
    assert.equal(mounted, access);
  }
});

test("Telegram channel selection accepts a single character while file search requires two", () => {
  assert.equal(telegram.pagedSearchTerm("  é ", "channels"), "é");
  assert.equal(telegram.pagedSearchTerm("  ", "channels"), undefined);
  assert.equal(telegram.pagedSearchTerm("  é ", "files"), undefined);
  assert.equal(telegram.pagedSearchTerm("  él ", "files"), "él");
});

test("Telegram files refresh on visibility and scope counts independently of page and situation", async () => {
  const { load, reset } = fixture();
  const hooks = load<typeof import("./use-telegram.ts")>("./use-telegram.ts");
  const requests: { query: string; variables: Record<string, unknown> }[] = [];
  const client = {
    query(query: string, variables: Record<string, unknown>) {
      requests.push({ query, variables });
      return {
        toPromise: async () => ({
          data: {
            telegramFiles: [{ messageId: variables.offset }],
            telegramFileCounts: { missing: 99 },
          },
        }),
      };
    },
  } as unknown as Parameters<typeof hooks.useTelegramFiles>[0];
  function render(
    visible: boolean,
    situation?: telegram.Situation,
    offset = 0,
    search = "demo",
  ) {
    reset();
    return hooks.useTelegramFiles(
      client,
      visible,
      {
        channelId: "9",
        kind: "SERIES",
        search: telegram.pagedSearchTerm(search, "files"),
        situation,
      },
      offset,
    );
  }
  render(false);
  assert.equal(requests.length, 0);
  const loading = render(true);
  loading.rows.retry();
  loading.counts.retry();
  render(true);
  await setImmediate();
  assert.equal(render(true).counts.data?.missing, 99);
  assert.deepEqual(
    requests.find((r) => r.query === api.fileCountsQuery)?.variables,
    { channelId: "9", kind: "SERIES", search: "demo" },
  );
  assert.equal(requests.length, 2);
  render(true, "MISSING", 50);
  await setImmediate();
  assert.equal(render(true, "MISSING", 50).rows.data?.[0].messageId, 50);
  assert.deepEqual(requests[2], {
    query: api.filesQuery,
    variables: {
      channelId: "9",
      kind: "SERIES",
      situation: "MISSING",
      offset: 50,
      limit: 50,
      search: "demo",
    },
  });
  render(false, "MISSING", 50);
  assert.equal(requests.length, 3);
  const restored = render(true, "MISSING", 50);
  restored.rows.retry();
  restored.counts.retry();
  render(true, "MISSING", 50);
  await setImmediate();
  assert.equal(requests.length, 5);
  const changed = render(true, "MISSING", 0, "new");
  assert.equal(changed.counts.data, undefined);
  assert.equal(changed.rows.data, undefined);
  assert.equal(requests.length, 7);
  await setImmediate();
  render(true, "MISSING", 0, "");
  await setImmediate();
  assert.equal(requests.length, 9);
  for (const short of ["x", "  é ", "𐐀", " "]) {
    render(true, "MISSING", 0, short);
    await setImmediate();
    assert.equal(requests.length, 9);
  }
  render(true, "MISSING", 0, "  céu ");
  assert.equal(requests.length, 11);
  assert.equal(requests.at(-1)?.variables.search, "céu");
});

test("a visible read refreshes only the current page and stops when the channel is idle", async (t) => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const { render, pending, respond, duplicates } = inventoryFixture();
  render(0);
  await respond(api.countsQuery, {
    telegramChannelCounts: {
      total: 1,
      suggested: 1,
      maybe: 0,
      none: 0,
      absent: 0,
      enabled: 1,
    },
  });
  render(0);
  const data = (reading: boolean) => ({
    telegramChannels: [{ id: "1", history: { reading } }],
  });
  await respond(api.channelsQuery, data(true));
  render(0);
  await respond(api.librariesQuery, { libraries: [] });
  render(0, undefined, null, false);
  t.mock.timers.tick(60_000);
  assert.equal(pending.size, 0);
  render(0);
  assert.deepEqual([...pending.keys()], [api.channelsQuery]);
  await respond(api.channelsQuery, data(true));
  render(0);
  t.mock.timers.tick(60_000);
  render(0);
  assert.deepEqual([...pending.keys()], [api.channelsQuery]);
  await respond(api.channelsQuery, data(false));
  render(0);
  t.mock.timers.tick(60_000);
  render(0);
  assert.equal(pending.size, 0);
  assert.deepEqual(duplicates, []);
});
