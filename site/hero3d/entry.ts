/* ==================== 打包入口：挂到 window.AtomConsole ==================== */
import { createConsole } from './console';
(window as any).AtomConsole = { create: createConsole };
