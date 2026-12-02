import { copyFile, cp, mkdir, readdir, rm } from "node:fs/promises";
import { resolve } from "node:path";
import { build } from "vite";
import react from "@vitejs/plugin-react";

const project = import.meta.dirname;
const sources = resolve(project, "../../plugins");
const output = resolve(sources, "bundled");

for (const id of ["opportunities", "xsec", "notifications"]) {
  const source = resolve(sources, id);
  const target = resolve(output, id);
  const panel = resolve(target, "panel");
  await rm(target, { recursive: true, force: true });
  await mkdir(panel, { recursive: true });
  for (const file of await readdir(source)) {
    if (file === "plugin.json" || file.endsWith(".ts")) {
      await copyFile(resolve(source, file), resolve(target, file));
    }
  }
  if (id === "opportunities") {
    await build({
      configFile: false,
      root: resolve(source, "panel"),
      base: "./",
      plugins: [react()],
      resolve: {
        alias: {
          react: resolve(project, "node_modules/react"),
          "react-dom": resolve(project, "node_modules/react-dom"),
        },
      },
      build: { outDir: panel, emptyOutDir: true, modulePreload: false },
    });
  } else {
    await cp(resolve(source, "panel"), panel, { recursive: true });
    await copyFile(resolve(sources, "sdk/panel.mjs"), resolve(panel, "host.mjs"));
    if (id === "xsec") await copyFile(
      resolve(project, "node_modules/lightweight-charts/dist/lightweight-charts.standalone.production.js"),
      resolve(panel, "chart.js"),
    );
  }
}
