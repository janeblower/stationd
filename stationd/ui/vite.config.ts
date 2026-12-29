import solid from "@solidjs/vite-plugin";
import { defineConfig } from "vite";
import { viteSingleFile } from "vite-plugin-singlefile";
import { mock } from "./mock/server.ts";

const speaker = process.env.STATIOND_UI;

// One self-contained index.html, embedded into the stationd binary.
export default defineConfig({
  plugins: [solid(), viteSingleFile(), ...(speaker ? [] : [mock()])],
  build: { target: "es2020" },
  server: speaker ? { proxy: { "/api": { target: speaker, secure: false } } } : {},
});
