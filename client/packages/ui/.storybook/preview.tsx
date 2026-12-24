import type { Preview } from "@storybook/react-vite";
import { useEffect } from "react";

import "../src/styles.css";

const preview: Preview = {
  globalTypes: {
    theme: {
      description: "Light or dark",
      toolbar: { title: "Theme", icon: "mirror", items: ["light", "dark"], dynamicTitle: true },
    },
  },
  initialGlobals: { theme: "light" },
  decorators: [
    (Story, context) => {
      const theme = context.globals["theme"] === "dark" ? "dark" : "light";
      useEffect(() => {
        document.documentElement.dataset["theme"] = theme;
      }, [theme]);
      return <Story />;
    },
  ],
  parameters: {
    layout: "padded",
    // Fail the a11y panel's checks, rather than only listing them.
    a11y: { test: "error" },
  },
};

export default preview;
