import { defineConfig } from "vite";
import solid from "@solidjs/vite-plugin";
import { viteSingleFile } from "vite-plugin-singlefile";

// One self-contained index.html, embedded into the stationd binary.
export default defineConfig({
  plugins: [solid(), viteSingleFile()],
  build: { target: "es2020" },
  server: {
    proxy: { "/api": process.env.STATIOND_UI ?? "http://127.0.0.1:8080" },
  },
});
