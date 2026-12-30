import { defineConfig } from "vite";
import { resolve } from "node:path";

export default defineConfig({
  // Tauri 自定义协议与生产包均按相对路径加载资源。
  base: "./",
  server: {
    port: 5173,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**"] },
  },
  build: {
    rollupOptions: {
      input: {
        main: resolve(__dirname, "index.html"),
        session: resolve(__dirname, "session.html"),
        hostBar: resolve(__dirname, "host-bar.html"),
        mobile: resolve(__dirname, "mobile.html"),
      },
    },
  },
});
