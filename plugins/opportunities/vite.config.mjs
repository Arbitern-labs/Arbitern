export default {
  root: "panel",
  build: {
    outDir: "../dist",
    emptyOutDir: true,
    rolldownOptions: {
      output: {
        entryFileNames: "panel.js",
        assetFileNames: "panel[extname]",
      },
    },
  },
};
