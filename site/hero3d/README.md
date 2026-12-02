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

## 衍生静态图

| 文件 | 用途 | 生成方式 |
|---|---|---|
| `../assets/hero/console-{dark,light}.webp` / `-sm.webp` | 文档首页大卡、SkillHub 首屏 | 无头 Chrome 以 `prefers-reduced-motion: reduce` 加载本场景（静态组装态），导出透明底画布后裁边 |
| `../assets/og.png` / `og-en.png` | 分享卡片（1200×630），全站 `og:image` | 同上渲染图 + 品牌标题排版后截图 |

改动 3D 场景外观后，记得重新生成这几张图。
