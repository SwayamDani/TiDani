import js from "@eslint/js";
import jsxA11y from "eslint-plugin-jsx-a11y";
import reactHooks from "eslint-plugin-react-hooks";
import globals from "globals";
import tseslint from "typescript-eslint";

const RAW_COLOUR = String.raw`\[#|^#(?:[0-9a-fA-F]{3}|[0-9a-fA-F]{6}|[0-9a-fA-F]{8})$|\b(?:rgba?|hsla?|oklch)\(`;
const brandOnly = "Use a brand colour token (bg-accent, text-muted, ...) from brand/tokens.json, not a raw colour.";

export default tseslint.config(
  { ignores: ["**/node_modules/", "**/dist/", "**/dist-electron/", "**/release/", "**/storybook-static/", "**/.wrangler/"] },
  js.configs.recommended,
  ...tseslint.configs.strictTypeChecked,
  jsxA11y.flatConfigs.recommended,
  reactHooks.configs.flat.recommended,
  {
    languageOptions: {
      globals: globals.browser,
      parserOptions: { projectService: true, tsconfigRootDir: import.meta.dirname },
    },
  },
  {
    files: ["**/*.ts", "**/*.tsx"],
    rules: {
      // Screens style through packages/ui and the brand tokens only.
      "no-restricted-syntax": [
        "error",
        { selector: "JSXAttribute[name.name='style']", message: "Style with classes from the brand tokens, not inline styles." },
        { selector: `Literal[value=/${RAW_COLOUR}/]`, message: brandOnly },
        { selector: `TemplateElement[value.raw=/${RAW_COLOUR}/]`, message: brandOnly },
      ],
    },
  },
  {
    files: ["**/*.ts", "**/*.tsx"],
    rules: {
      // TanStack Router's redirect() is thrown by design.
      "@typescript-eslint/only-throw-error": ["error", { allow: [{ from: "package", package: "@tanstack/router-core", name: "Redirect" }] }],
    },
  },
  {
    // Only packages/api reaches the cloud, so auth, retries and response checks live in one place.
    files: ["**/*.ts", "**/*.tsx"],
    ignores: ["packages/api/**"],
    rules: {
      "no-restricted-globals": [
        "error",
        { name: "fetch", message: "Call the cloud through @tidani/api." },
        { name: "WebSocket", message: "Open sockets through @tidani/api." },
        { name: "XMLHttpRequest", message: "Call the cloud through @tidani/api." },
        { name: "EventSource", message: "Call the cloud through @tidani/api." },
      ],
    },
  },
  {
    // The node agent, on 127.0.0.1: not the cloud, so it isn't reached through @tidani/api.
    files: ["apps/desktop/electron/agent.ts"],
    rules: { "no-restricted-globals": "off" },
  },
  {
    files: ["**/*.js", "**/*.mjs"],
    extends: [tseslint.configs.disableTypeChecked],
  },
);
