# 首屏 3D 机械控制台

来源：设计交付包「AtomCode-首页交付包」（Figma Make Version 30）的 `src/console.ts`。

| 文件 | 说明 |
|---|---|
| `console.ts` | three.js 场景，官网适配：深浅主题 `setTheme()`、中英文 `setLang()`、滚轮不缩放、触屏保留竖向滚动、离屏暂停渲染 |
| `entry.ts` | 打包入口，挂到 `window.AtomConsole.create(host, {light, zh})` |
| `build.mjs` | esbuild 打包为 `../assets/console3d.js`（IIFE，含 three.js 0.187.0，约 600KB / gzip 150KB） |

产物已提交，官网本身无需构建、双击即开。只有修改 `console.ts` 时才需要：

```
cd site/hero3d && npm i && npm run build
```

模型 / 集成图标、像素小人在 `../assets/hero/`。
