import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import test from "node:test";
import ts from "typescript";

// Exercise the Radix auto-focus callbacks without mounting a portal in Node.
const { outputText } = ts.transpileModule(
  readFileSync(
    new URL("../../components/common/confirm-dialog.tsx", import.meta.url),
    "utf8",
  ),
  {
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      jsx: ts.JsxEmit.ReactJSX,
    },
  },
);

function openDialog(props: object, fields: string[]) {
  const focused: string[] = [];
  class Control {
    isConnected = true;
    name: string;
    constructor(name: string) {
      this.name = name;
    }
    focus() {
      focused.push(this.name);
    }
    querySelector(selector: string) {
      const first = fields.find((field) => {
        const [tag, state] = field.split(":");
        if (state === "disabled" && selector.includes(":enabled")) return false;
        if (state === "hidden" && selector.includes(':not([type="hidden"])'))
          return false;
        return selector.includes(tag);
      });
      return first ? new Control(first) : null;
    }
  }
  const document = { activeElement: new Control("trigger") };
  const content: {
    onOpenAutoFocus?: (event: Event) => void;
    onCloseAutoFocus?: (event: Event) => void;
  } = {};
  function jsx(
    type: string,
    props: { ref?: { current: Control }; id?: string },
  ) {
    if (type === "content") Object.assign(content, props);
    if (props.ref) props.ref.current = new Control(props.id ?? type);
    return { type, props };
  }
  const modules: Record<string, unknown> = {
    react: { useRef: () => ({ current: null }) },
    "react/jsx-runtime": { jsx, jsxs: jsx },
    "radix-ui": { Dialog: { Content: "content" } },
    "@/components/ui/button": { Button: "button" },
    "@/lib/utils": { cn: () => "" },
  };
  const exports = {} as { ConfirmDialog: (props: object) => void };
  new Function("require", "exports", "document", "HTMLElement", outputText)(
    (name: string) => modules[name],
    exports,
    document,
    Control,
  );
  exports.ConfirmDialog({
    open: true,
    cancelButtonId: "cancel",
    confirmButtonId: "confirm",
    children: fields,
    ...props,
  });
  const event = new Event("open", { cancelable: true });
  content.onOpenAutoFocus!(event);
  assert.ok(event.defaultPrevented);
  content.onCloseAutoFocus!(new Event("close", { cancelable: true }));
  return focused;
}

test("password retry focuses the first enabled field even before confirmation is available", () => {
  assert.deepEqual(
    openDialog({ confirmButtonVariant: "default", confirmDisabled: true }, [
      "input:hidden",
      "input:disabled",
      "input",
      "textarea",
    ]),
    ["input", "trigger"],
  );
});

test("a field takes precedence over destructive cancel", () => {
  assert.deepEqual(openDialog({}, ["textarea"]), ["textarea", "trigger"]);
});

test("without fields, destructive and disabled confirmations focus cancel", () => {
  assert.deepEqual(openDialog({}, []), ["cancel", "trigger"]);
  assert.deepEqual(openDialog({}, ["input:disabled"]), ["cancel", "trigger"]);
  assert.deepEqual(
    openDialog({ confirmButtonVariant: "default", confirmDisabled: true }, []),
    ["cancel", "trigger"],
  );
  assert.deepEqual(openDialog({ confirmButtonVariant: "default" }, []), [
    "confirm",
    "trigger",
  ]);
  assert.deepEqual(openDialog({ isBusy: true }, []), ["section", "trigger"]);
});
