import { defineConfig } from "astro/config";

// Vercel sets this to the domain of the published site.
const domain = process.env.VERCEL_PROJECT_PRODUCTION_URL;

export default defineConfig({
  site: domain ? `https://${domain}` : "http://localhost:4321",
  trailingSlash: "never",
  // One request less before the first paint: the styles are small enough to go into each page.
  build: { format: "file", inlineStylesheets: "always" },
  // The shortcuts come from ../docs/kaido.
  vite: { server: { fs: { allow: [".."] } } },
});
