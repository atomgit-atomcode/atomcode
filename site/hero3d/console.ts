import * as THREE from 'three';
import { OrbitControls } from 'three/addons/controls/OrbitControls.js';
import { RoundedBoxGeometry } from 'three/addons/geometries/RoundedBoxGeometry.js';
import { RoomEnvironment } from 'three/addons/environments/RoomEnvironment.js';

type Key = {
  group: THREE.Group; rest: number; time: number; led: THREE.Mesh; name: string; hover: number;
  base: THREE.Object3D; ring: THREE.Mesh; echo: string; pitch: number;   // 所在模块 / 敲击波纹 / 屏幕回显 / 音高
};
// 屏幕回显：按哪个键，主屏就打出什么
const ECHO: Record<string, string> = { 内核: 'Rs', 终端: '>_', '21种能力': '21', MIT: 'MIT', 上排点号: '•', 下排点号: '•' };

/* ==================== AtomCode 首屏 3D 控制台 ====================
 * 源自设计交付包（Figma Make Version 30），在官网中做了以下适配：
 *   - 深色 / 浅色两套曝光与环境光，setTheme() 实时切换
 *   - 滚轮不缩放（避免劫持整页滚动），触屏保留竖向滚动，仅横向拖动旋转
 *   - 离屏或标签页隐藏时停止渲染；prefers-reduced-motion 下按需重绘静态场景
 *   - 中英文无障碍标签 setLang()
 *   - 动效：入场组装、空闲自主回路（键帽依次按下→屏幕 ✓）、指针视差与呼吸、悬停抬起、滚动拆解 setExplode()
 * 由 build.mjs 打包为 ../assets/console3d.js（IIFE，含 three.js），页面双击即开。
 */
type Opts = { light?: boolean; zh?: boolean; onAvailabilityChange?: (available: boolean) => void };
export function createConsole(host: HTMLDivElement, opts: Opts = {}) {
  let zh = opts.zh !== false;
  const scene = new THREE.Scene();
  const lightingScale = 0.8;
  const renderer = new THREE.WebGLRenderer({ antialias: true, alpha: true, preserveDrawingBuffer: true });
  renderer.setPixelRatio(Math.min(window.devicePixelRatio, 2));
  renderer.setSize(host.clientWidth, host.clientHeight);
  renderer.toneMapping = THREE.ACESFilmicToneMapping;
  renderer.toneMappingExposure = 1.05;
  renderer.shadowMap.enabled = true;
  renderer.shadowMap.type = THREE.PCFSoftShadowMap;
  host.appendChild(renderer.domElement);
  const motionPreference = window.matchMedia('(prefers-reduced-motion: reduce)');
  let still = motionPreference.matches;
  let contextAvailable = true;
  const ariaIdle = () => zh
    ? 'AtomCode 三维机械控制台。拖动或按方向键旋转，加减号缩放，双击空白或按 R 恢复构图，点击键帽按压。'
    : 'AtomCode 3D mechanical console. Drag or use arrow keys to rotate, +/- to zoom, double-click empty space or press R to reset, click a keycap to press it.';
  renderer.domElement.setAttribute('aria-label', ariaIdle());
  renderer.domElement.setAttribute('role', 'img');
  renderer.domElement.tabIndex = 0;
  renderer.domElement.style.cursor = 'grab';
  let pmrem = new THREE.PMREMGenerator(renderer);
  function makeEnvironment() {
    const room = new RoomEnvironment();
    try { return pmrem.fromScene(room, 0.04); }
    finally { room.dispose(); }
  }
  let environment = makeEnvironment();
  scene.environment = environment.texture;
  scene.environmentIntensity = lightingScale;
  const camera = new THREE.PerspectiveCamera(29, host.clientWidth / host.clientHeight, 0.1, 100);
  const controls = new OrbitControls(camera, renderer.domElement);
  // OrbitControls disables touch scrolling when it connects, including on hybrid devices.
  renderer.domElement.style.touchAction = 'pan-y';
  controls.enableDamping = !still;
  controls.dampingFactor = 0.085;
  controls.enablePan = false;
  controls.minPolarAngle = 0.14;
  controls.maxPolarAngle = Math.PI * 0.49;
  controls.minDistance = 10;
  controls.maxDistance = 80;
  controls.rotateSpeed = 0.65;
  controls.enableZoom = false;  // 长页面里滚轮要留给页面滚动
  const target = new THREE.Vector3(0, 1.05, 0.6);
  const defaultOffset = new THREE.Vector3(4.974062, 26.844332, 12.00083);
  function reset() {
    const aspect = host.clientWidth / host.clientHeight;
    const distance = Math.max(defaultOffset.length(), 19.8 / aspect);
    camera.position.copy(defaultOffset).setLength(distance).add(target);
    controls.target.copy(target);
    // Keep Make's camera direction and adjust framing for the hero column.
    // 构图：按「模型占画布宽度的比例」定缩放。桌面四角有标签，窄画布（430px）收小、宽画布（≥720px）放大；
    // 手机标签在画布外，沿用设计稿的 1.55
    const phone = window.matchMedia('(max-width:760px), (max-height:500px) and (orientation:landscape)').matches;  // 与页面手机断点一致
    const fill = 0.037 + 0.012 * THREE.MathUtils.clamp((host.clientWidth - 430) / 290, 0, 1);
    camera.zoom = phone ? 1.55 : fill * distance * aspect;
    camera.updateProjectionMatrix();
    controls.update();
  }
  const keyLight = new THREE.DirectionalLight(0xf1f8ff, 4.5 * lightingScale);
  keyLight.position.set(-5, 10, 6);
  keyLight.castShadow = true;
  keyLight.shadow.mapSize.set(2048, 2048);
  keyLight.shadow.camera.left = keyLight.shadow.camera.bottom = -7;
  keyLight.shadow.camera.right = keyLight.shadow.camera.top = 7;
  keyLight.shadow.normalBias = 0.025;
  keyLight.shadow.bias = -0.00015;
  keyLight.shadow.radius = 4;
  scene.add(keyLight);
  const rim = new THREE.DirectionalLight(0xd2e9ff, 3 * lightingScale);
  rim.position.set(6, 5, -4);
  scene.add(rim, new THREE.HemisphereLight(0xe3f0ff, 0x45484f, 1.5 * lightingScale));
  const soft = new THREE.DirectionalLight(0xffffff, 1.5 * lightingScale);
  soft.position.set(-6, 2, -5);
  scene.add(soft);
  const model = new THREE.Group();
  scene.add(model);
  const silver = new THREE.MeshStandardMaterial({ color: '#c3c9cd', metalness: 0.83, roughness: 0.28 });
  const edge = new THREE.MeshStandardMaterial({ color: '#e3e5e7', metalness: 0.72, roughness: 0.24 });
  const dark = new THREE.MeshStandardMaterial({ color: '#191d20', metalness: 0.65, roughness: 0.3 });
  const black = new THREE.MeshStandardMaterial({ color: '#070a0b', roughness: 0.38 });
  const white = new THREE.MeshPhysicalMaterial({ color: '#e9e9e5', metalness: 0.12, roughness: 0.28, clearcoat: 0.35 });
  const keys: Key[] = [];
  const hitTargets: THREE.Object3D[] = [];
  function box(parent: THREE.Object3D, w: number, h: number, d: number, x: number, y: number, z: number, material: THREE.Material, radius = 0.1) {
    const geo = new RoundedBoxGeometry(w, h, d, 4, Math.min(radius, h / 2, w / 2, d / 2));
    const mesh = new THREE.Mesh(geo, material);
    mesh.position.set(x, y, z);
    mesh.castShadow = mesh.receiveShadow = true;
    parent.add(mesh);
    return mesh;
  }
  function cylinder(parent: THREE.Object3D, radius: number, height: number, x: number, y: number, z: number, material: THREE.Material) {
    const mesh = new THREE.Mesh(new THREE.CylinderGeometry(radius, radius, height, 24), material);
    mesh.position.set(x, y, z);
    mesh.castShadow = mesh.receiveShadow = true;
    parent.add(mesh);
    return mesh;
  }
  function screw(parent: THREE.Object3D, x: number, y: number, z: number) {
    cylinder(parent, 0.093, 0.012, x, y, z, dark);
    cylinder(parent, 0.064, 0.018, x, y + 0.004, z, silver);
    box(parent, 0.065, 0.007, 0.017, x, y + 0.016, z, black, 0.005);
    box(parent, 0.017, 0.007, 0.065, x, y + 0.017, z, black, 0.005);
  }
  function led(parent: THREE.Object3D, x: number, y: number, z: number, color = '#3be5ff', top = false) {
    const material = new THREE.MeshStandardMaterial({ color, emissive: color, emissiveIntensity: 3.5, roughness: 0.17 });
    if (top) {
      cylinder(parent, 0.11, 0.025, x, y, z, silver);
      return cylinder(parent, 0.077, 0.034, x, y + 0.01, z, material);
    }
    box(parent, 0.22, 0.105, 0.028, x, y, z, dark, 0.035);
    return box(parent, 0.145, 0.065, 0.04, x, y, z + 0.014, material, 0.03);
  }
  function port(parent: THREE.Object3D, x: number, y: number, z: number, right = false) {
    const group = new THREE.Group();
    group.position.set(x, y, z);
    if (right) group.rotation.y = Math.PI / 2;
    parent.add(group);
    box(group, 0.86, 0.33, 0.035, 0, 0, 0, dark, 0.07);
    box(group, 0.52, 0.155, 0.045, 0, 0, 0.021, silver, 0.065);
    box(group, 0.45, 0.1, 0.049, 0, 0, 0.027, black, 0.045);
    box(group, 0.3, 0.024, 0.052, 0, -0.012, 0.035, dark, 0.01);
  }
  function base(x: number, z: number, w: number, d: number, h: number) {
    const group = new THREE.Group();
    group.position.set(x, 0, z);
    model.add(group);
    box(group, w - 0.1, 0.11, d - 0.1, 0, 0.1, 0, dark, 0.16);
    box(group, w, h - 0.1, d, 0, h / 2 + 0.1, 0, silver, 0.17);
    box(group, w + 0.014, 0.035, d + 0.014, 0, h - 0.07, 0, dark, 0.14);
    box(group, w + 0.025, 0.13, d + 0.025, 0, h + 0.015, 0, edge, 0.16);
    for (const a of [-1, 1]) for (const b of [-1, 1]) screw(group, a * (w / 2 - 0.18), h + 0.085, b * (d / 2 - 0.18));
    port(group, -0.14, h * 0.47, d / 2 + 0.012);
    port(group, w / 2 + 0.012, h * 0.47, -0.12, true);
    for (let i = 0; i < 6; i++) {
      box(group, 0.025, 0.07, 0.15, w / 2 + 0.016, h * 0.32, -d / 2 + 0.35 + i * 0.22, black, 0.025);
      box(group, 0.19, 0.055, 0.022, -w / 2 + 0.3 + i * 0.22, h * 0.4, -d / 2 - 0.01, black, 0.02);
    }
    return group;
  }
  function text(parent: THREE.Object3D, w: number, d: number, y: number, draw: (ctx: CanvasRenderingContext2D) => void, x = 0, z = 0) {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1024;
    const ctx = canvas.getContext('2d')!;
    ctx.textAlign = 'center';
    ctx.textBaseline = 'middle';
    draw(ctx);
    const texture = new THREE.CanvasTexture(canvas);
    texture.colorSpace = THREE.SRGBColorSpace;
    texture.anisotropy = renderer.capabilities.getMaxAnisotropy();
    const mesh = new THREE.Mesh(new THREE.PlaneGeometry(w, d), new THREE.MeshBasicMaterial({ map: texture, transparent: true, depthWrite: false, polygonOffset: true, polygonOffsetFactor: -2 }));
    mesh.rotation.x = -Math.PI / 2;
    mesh.position.set(x, y, z);
    parent.add(mesh);
    return (paint: typeof draw) => {
      ctx.clearRect(0, 0, canvas.width, canvas.height);
      ctx.save();
      paint(ctx);
      ctx.restore();
      texture.needsUpdate = true;
    };
  }
  function caption(ctx: CanvasRenderingContext2D, label: string, size: number, y: number, color = '#ffffff', { weight = 500, strokeWidth = 0 } = {}) {
    ctx.fillStyle = color;
    ctx.font = `${weight} ${size}px "Arial", "Noto Sans SC", "Microsoft YaHei", sans-serif`;
    if (strokeWidth > 0) {
      ctx.save();
      ctx.strokeStyle = color;
      ctx.lineWidth = strokeWidth;
      ctx.lineJoin = 'round';
      ctx.strokeText(label, 512, y);
      ctx.restore();
    }
    ctx.fillText(label, 512, y);
  }
  function outline(parent: THREE.Object3D, w: number, d: number, y: number, color: string) {
    const r = 0.17, shape = new THREE.Shape();
    shape.moveTo(-w / 2 + r, -d / 2);
    shape.lineTo(w / 2 - r, -d / 2);
    shape.quadraticCurveTo(w / 2, -d / 2, w / 2, -d / 2 + r);
    shape.lineTo(w / 2, d / 2 - r);
    shape.quadraticCurveTo(w / 2, d / 2, w / 2 - r, d / 2);
    shape.lineTo(-w / 2 + r, d / 2);
    shape.quadraticCurveTo(-w / 2, d / 2, -w / 2, d / 2 - r);
    shape.lineTo(-w / 2, -d / 2 + r);
    shape.quadraticCurveTo(-w / 2, -d / 2, -w / 2 + r, -d / 2);
    const pts = shape.getPoints(64).map(p => new THREE.Vector3(p.x, y, p.y));
    const line = new THREE.LineLoop(new THREE.BufferGeometry().setFromPoints(pts), new THREE.LineBasicMaterial({ color, transparent: true, opacity: 0.85 }));
    parent.add(line);
  }
  function key(
    parent: THREE.Group, y: number, w: number, d: number, h: number, color: string, name: string,
    draw: (ctx: CanvasRenderingContext2D) => void,
    options: { x?: number; z?: number; opaque?: boolean; transmission?: number; frosted?: boolean; lamp?: THREE.Mesh } = {},
  ) {
    const { x = 0, z = 0, opaque = false, transmission = 0.62, frosted = true, lamp } = options;
    box(parent, w + 0.09, 0.12, d + 0.09, x, y, z, dark, 0.15);
    const stemMat = new THREE.MeshStandardMaterial({ color, metalness: 0.25, roughness: 0.28 });
    box(parent, w * 0.5, 0.16, d * 0.5, x, y + 0.1, z, stemMat);
    const group = new THREE.Group();
    group.position.set(x, y + 0.12, z);
    parent.add(group);
    box(group, w * 0.29, h * 0.78, d * 0.29, 0, h * 0.36, 0, dark, 0.08);
    box(group, w * 0.43, h * 0.12, d * 0.19, 0, h * 0.55, 0, stemMat, 0.04);
    const material = opaque ? white : new THREE.MeshPhysicalMaterial({
      color, metalness: 0.02, roughness: frosted ? 0.29 : 0.11, transmission, thickness: 0.48,
      ior: 1.46, clearcoat: frosted ? 0.45 : 1, clearcoatRoughness: frosted ? 0.23 : 0.08,
      attenuationColor: new THREE.Color(color), attenuationDistance: 2.3,
    });
    const shell = box(group, w, h, d, 0, h / 2, 0, material, Math.min(0.19, h * 0.25));
    const pos = shell.geometry.attributes.position;
    for (let i = 0; i < pos.count; i++) {
      const taper = 1 - 0.13 * (pos.getY(i) / h + 0.5);
      pos.setX(i, pos.getX(i) * taper);
      pos.setZ(i, pos.getZ(i) * taper);
    }
    shell.geometry.computeVertexNormals();
    if (!opaque) outline(group, w * 0.83, d * 0.83, h + 0.003, new THREE.Color(color).lerp(new THREE.Color('white'), 0.65).getStyle());
    text(group, w * 0.79, d * 0.79, h + 0.012, draw);
    const indicator = lamp ?? led(parent, x + w * 0.32, y - 0.2, d / 2 + 0.15, opaque ? '#8fff30' : '#57ddff');
    // 敲击波纹：键帽顶面一圈光环，按下时向外扩散淡出
    const ring = new THREE.Mesh(new THREE.RingGeometry(0.47, 0.5, 64), new THREE.MeshBasicMaterial({
      color: new THREE.Color(color).lerp(new THREE.Color('white'), 0.5), transparent: true, opacity: 0, depthWrite: false, blending: THREE.AdditiveBlending,
    }));
    ring.rotation.x = -Math.PI / 2;
    ring.position.y = h + 0.03;
    ring.scale.setScalar(Math.max(w, d));
    ring.userData.s = Math.max(w, d);
    ring.visible = false;
    group.add(ring);
    const entry = { group, rest: group.position.y, time: -100, led: indicator, name, hover: 0, base: parent, ring, echo: ECHO[name] ?? name, pitch: 1.2 - Math.min(w, d) * 0.12 };
    keys.push(entry);
    shell.userData.key = entry;
    hitTargets.push(shell);
    return group;
  }
  function ribbon(parent: THREE.Group, x: number, y: number, z: number, length = 0.85) {
    const curve = new THREE.CatmullRomCurve3([
      new THREE.Vector3(0, 0, 0), new THREE.Vector3(0, -0.06, 0.25),
      new THREE.Vector3(0, -0.28, 0.36), new THREE.Vector3(0, -length, 0.38),
      new THREE.Vector3(0, -length - 0.1, 0.28),
    ]);
    const group = new THREE.Group();
    group.position.set(x, y, z);
    parent.add(group);
    box(group, 0.7, 0.26, 0.04, 0, 0, -0.015, black, 0.04);
    const orange = new THREE.MeshStandardMaterial({ color: '#f48705', metalness: 0.55, roughness: 0.26 });
    for (let i = 0; i < 18; i++) {
      const rib = new THREE.Mesh(new THREE.TubeGeometry(curve, 24, 0.019, 6, false), orange);
      rib.position.x = (i - 8.5) * 0.032;
      rib.castShadow = true;
      group.add(rib);
    }
  }
  // Seven separate, tightly fitted chassis; each retains its own walls and seams.
  const ac = base(0.15, -2.15, 2.48, 2.35, 1.47);
  box(ac, 2.29, 0.44, 2.16, 0, 1.72, 0, dark, 0.2);
  box(ac, 2.28, 0.78, 2.16, 0, 2.15, 0, white, 0.24);
  box(ac, 1.79, 0.045, 1.7, 0, 2.55, 0, silver, 0.18);
  const glass = new THREE.MeshPhysicalMaterial({ color: '#101816', roughness: 0.18, metalness: 0.23, clearcoat: 1 });
  box(ac, 1.69, 0.045, 1.6, 0, 2.575, 0, glass, 0.16);
  function paintScreenLabel(ctx: CanvasRenderingContext2D, label: string) {
    ctx.shadowColor = '#54ff17'; ctx.shadowBlur = 24;
    caption(ctx, label, label.length > 2 ? 330 : 430, 520, '#8cff24', { weight: 800, strokeWidth: 10 });
  }
  const screenSymbols = ['Lp', 'Vf', 'Ud', 'Gl', 'Td', 'Cl', 'Gp', 'Ds', 'Gm', 'Qw', 'Ol', 'Ag', 'Sy', 'Tc', 'Br', 'Cg', 'Mc', 'Sk', 'Vl', 'Qr', 'Ij'];
  const repaintScreen = text(ac, 1.5, 1.45, 2.602, ctx => {
    ctx.save();
    paintScreenLabel(ctx, 'Ac');
    ctx.restore();
  });
  const screenStartedAt = performance.now();
  const screenInterval = 2000;
  let lastScreenStep = 0;
  let lastScreenPhase = 3;
  let checkUntil = -1, lastChecking = false;   // 自主回路验证通过时，屏幕亮 ✓
  let echo = '', echoUntil = -1, lastEcho = '';  // 键帽回显
  const symbolAt = (step: number) => step === 0 ? 'Ac' : screenSymbols[(step - 1) % screenSymbols.length];

  function updateScreen() {
    const elapsed = performance.now() - screenStartedAt;
    const step = Math.floor(elapsed / screenInterval);
    const phase = step > 0 ? Math.min(3, Math.floor((elapsed % screenInterval) / 55)) : 3;
    const t = performance.now() / 1000;
    const checking = t < checkUntil;
    const echoing = !checking && t < echoUntil ? echo : '';
    if (step === lastScreenStep && phase === lastScreenPhase && checking === lastChecking && echoing === lastEcho) return;
    lastScreenStep = step;
    lastScreenPhase = phase;
    lastChecking = checking;
    lastEcho = echoing;
    if (checking) { repaintScreen(ctx => paintScreenLabel(ctx, '✓')); return; }
    if (echoing) { repaintScreen(ctx => paintScreenLabel(ctx, echoing)); return; }
    const next = symbolAt(step);
    repaintScreen(ctx => {
      if (phase === 3) {
        paintScreenLabel(ctx, next);
        return;
      }

      const previous = symbolAt(step - 1);
      for (const [index, top] of [210, 370, 510, 625].entries()) {
        ctx.save();
        ctx.beginPath();
        ctx.rect(90, top, 844, [154, 134, 109, 164][index]);
        ctx.clip();
        const offset = (index % 2 === 0 ? -1 : 1) * (phase === 1 ? 62 : 30);
        const label = (index + phase) % 3 === 0 ? previous : next;
        ctx.translate(offset, 0);
        caption(ctx, label, 430, 520, '#36cbda', { weight: 800, strokeWidth: 10 });
        ctx.translate(-19, 0);
        caption(ctx, label, 430, 520, '#ed75ed', { weight: 800, strokeWidth: 10 });
        ctx.translate(10, 0);
        caption(ctx, label, 430, 520, '#8cff24', { weight: 800, strokeWidth: 10 });
        ctx.restore();
      }

      const y = [425, 530, 595][phase];
      ctx.beginPath();
      ctx.moveTo(95, y + 30);
      for (const [x, rise] of [[265, -18], [392, 23], [491, -39], [628, 14], [770, -27], [929, -44]]) {
        ctx.lineTo(x, y + rise);
      }
      ctx.lineJoin = 'round';
      ctx.shadowColor = '#79ffc2';
      ctx.shadowBlur = 24;
      ctx.strokeStyle = '#b5ffd3';
      ctx.lineWidth = phase === 1 ? 11 : 6;
      ctx.stroke();
    });
  }
  for (const x of [-0.94, 0.94]) for (const z of [-0.88, 0.88]) screw(ac, x, 2.48, z);
  led(ac, 0.78, 1.99, 1.085);
  const blueGlass = { color: '#23AEFF', transmission: 0.8, frosted: true };
  const blue = base(-2.28, -1.55, 2.25, 2.35, 1.04);
  key(blue, 1.16, 2.02, 2.08, 0.92, blueGlass.color, '内核', ctx => {
    caption(ctx, '[Rs]', 245, 370, '#ffffff', { weight: 700, strokeWidth: 12 });
    caption(ctx, '4g⁸内核配置', 125, 625, '#ffffff', { weight: 700, strokeWidth: 6 });
  }, blueGlass);
  ribbon(blue, -0.18, 0.77, 1.19, 0.64);
  const terminal = base(-0.13, 0.34, 2.03, 2.23, 0.89);
  const terminalKey = key(terminal, 1.02, 1.93, 2.08, 0.73, '#f4f2e9', '终端', ctx => caption(ctx, '终端', 185, 790, '#181c1b'), { opaque: true });
  box(terminalKey, 1.05, 0.048, 0.85, 0, 0.744, -0.24, silver, 0.07);
  box(terminalKey, 0.94, 0.027, 0.73, 0, 0.78, -0.24, glass, 0.055);
  text(terminalKey, 0.8, 0.62, 0.799, ctx => caption(ctx, '>_', 480, 470), 0, -0.24);
  const green = '#83C43E';
  const ability = base(2.26, -0.53, 2.12, 2.22, 0.91);
  box(ability, 2.04, 0.16, 2.14, 0, 1.09, 0, silver, 0.17);
  key(ability, 1.19, 1.91, 1.97, 0.82, green, '21种能力', ctx => {
    caption(ctx, '21', 280, 365, '#000000', { weight: 700, strokeWidth: 14 });
    caption(ctx, '种能力', 164, 645, '#000000');
  });
  for (let i = 0; i < 5; i++) {
    const socket = cylinder(ability, 0.09, 0.075, 1.08, 0.57, -0.6 + i * 0.26, i === 3 ? new THREE.MeshStandardMaterial({ color: '#e8a22d', metalness: 0.8 }) : dark);
    socket.rotation.z = Math.PI / 2;
  }
  const status = base(-2.34, 0.73, 2.11, 1.92, 0.66);
  box(status, 1.86, 0.13, 1.65, 0, 0.79, 0, edge, 0.18);
  text(status, 0.9, 0.9, 0.858, ctx => caption(ctx, '命令行', 200, 512, '#22282b'), -0.225, -0.24);
  led(status, -0.37, 0.873, 0.2, '#12caff', true);
  cylinder(status, 0.075, 0.025, -0.08, 0.873, 0.2, dark);
  for (let i = 0; i < 5; i++) cylinder(status, 0.025 - i * 0.0025, 0.012, 0.13 + i * 0.1, 0.868, 0.2, dark);
  const pink = '#E14680';
  const mit = base(-2.05, 2.77, 2.18, 2.08, 0.66);
  key(mit, 0.81, 1.98, 1.88, 0.85, pink, 'MIT', ctx => {
    ctx.strokeStyle = '#000000'; ctx.lineWidth = 22; ctx.lineJoin = 'round';
    ctx.strokeRect(370, 155, 284, 300);
    for (let i = 0; i < 3; i++) { ctx.beginPath(); ctx.moveTo(425, 230 + i * 75); ctx.lineTo(600, 230 + i * 75); ctx.stroke(); }
    caption(ctx, 'MIT', 230, 700, '#000000', { weight: 700, strokeWidth: 12 });
  }, { transmission: 0 });
  const numbers = base(0.43, 2.94, 2.58, 2.79, 0.59);
  box(numbers, 2.32, 0.13, 2.52, 0, 0.73, 0, silver, 0.2);
  box(numbers, 2.16, 0.065, 1.87, 0, 0.8, 0, black, 0.12);
  const columnPitch = 0.71;
  const rowPitch = 0.9;
  const keypadRows = [
    [{ label: '5', color: pink, transmission: 0 }, { label: '.', ...blueGlass }, { label: '2', color: green }],
    [{ label: '.', color: green }, { label: '1', color: pink, transmission: 0 }, { label: '0', ...blueGlass }],
  ];
  for (const [row, rowKeys] of keypadRows.entries()) {
    for (const [column, { label, color, transmission, frosted }] of rowKeys.entries()) {
      const x = (column - 1) * columnPitch;
      const z = (row - 0.5) * rowPitch;
      const name = label === '.' ? (row === 0 ? '上排点号' : '下排点号') : label;
      const lamp = led(numbers, (row * 3 + column - 2.5) * 0.27, 0.801, 1.075, '#57ddff', true);
      key(numbers, 0.85, 0.61, 0.75, 0.44, color, name, ctx => {
        if (label === '.') {
          ctx.fillStyle = '#17220e';
          ctx.beginPath();
          ctx.arc(512, 610, 76, 0, Math.PI * 2);
          ctx.fill();
        } else {
          caption(ctx, label, 640, 520, '#17220e');
        }
      }, { x, z, transmission, frosted, lamp });
    }
  }
  ribbon(numbers, -0.25, 0.44, 1.42, 0.66);
  const stripMat = new THREE.MeshStandardMaterial({ color: '#b3ff42', emissive: '#7bff12', emissiveIntensity: 2.1, roughness: 0.24 });
  box(numbers, 0.065, 0.11, 1.55, 1.32, 0.52, -0.1, dark, 0.04);
  box(numbers, 0.074, 0.045, 1.42, 1.33, 0.52, -0.1, stripMat, 0.022);
  led(numbers, 0.92, 0.38, 1.41);
  model.position.x = 0.25;

  /* ==================== 动效：组装 · 自主回路 · 视差 · 滚动拆解 ==================== */
  const modules = [ac, terminal, blue, ability, status, numbers, mit];  // 组装顺序：屏幕先落，再向外扩散
  let assembleAt = still ? -100 : Infinity;     // 第一次真正渲染时开始组装
  let explode = 0, explodeTarget = 0;           // 0=合体 1=爆炸图（随页面滚出逐渐拆开）
  const tilt = { x: 0, y: 0, tx: 0, ty: 0 };
  let lastUser = -100;                          // 用户最近一次操作；操作后 6 秒内不自动演示
  // 自主回路：终端输入 → 内核 → 能力 → 小键盘敲入 → 屏幕亮 ✓（对应「读、改、跑、验」）
  const loopSeq = ['终端', '内核', '21种能力', '2', '1', '0'];
  const loopStep = 0.3;
  let loopAt = -100, loopIdx = loopSeq.length, loopNext = 2.6;
  let hovered: Key | undefined;
  const homes = modules.map(g => g.position.clone());   // 各模块合体时的位置，拆解时沿中心向外散开
  if (!still) modules.forEach((g, i) => { g.position.y = 2.8 + i * 0.35; });  // 首帧前先悬空，避免闪一下合体态
  // 按压曲线：50ms 快速触底 → 停 60ms → 阻尼弹簧回弹（略微冲过静止位，像真实轴体）
  const pressDepth = (e: number) => {
    const D = 0.16;
    if (e < 0 || e > 0.7) return 0;
    if (e < 0.05) return D * (1 - Math.pow(1 - e / 0.05, 2));
    if (e < 0.11) return D;
    const r = e - 0.11;
    return D * Math.exp(-11 * r) * Math.cos(24 * r);
  };
  const easeOutBack = (k: number) => 1 + 2.70158 * Math.pow(k - 1, 3) + 1.70158 * Math.pow(k - 1, 2);
  const fine = window.matchMedia('(hover:hover) and (pointer:fine)').matches;
  function pointerTilt(e: PointerEvent) {
    if (still) return;
    tilt.ty = (e.clientX / window.innerWidth - 0.5) * 0.24;
    tilt.tx = (e.clientY / window.innerHeight - 0.5) * 0.1;
  }
  if (fine) window.addEventListener('pointermove', pointerTilt, { passive: true });
  const raycaster = new THREE.Raycaster();
  const pointer = new THREE.Vector2();
  let down = { x: 0, y: 0, time: 0 }, moved = false, lastTap = 0, touches = 0;
  const canvas = renderer.domElement;
  const now = () => performance.now() / 1000;
  function pick(event: PointerEvent) {
    const rect = canvas.getBoundingClientRect();
    pointer.set((event.clientX - rect.left) / rect.width * 2 - 1, -(event.clientY - rect.top) / rect.height * 2 + 1);
    raycaster.setFromCamera(pointer, camera);
    return raycaster.intersectObjects(hitTargets, false)[0]?.object.userData.key as Key | undefined;
  }
  /* ==================== 敲击音效（WebAudio 合成，无音频文件；仅用户亲手点击时发声） ==================== */
  let audio: AudioContext | undefined;
  function clack(pitch: number) {
    try {
      audio ??= new AudioContext();
      const a = audio, t0 = a.currentTime;
      const tick = (at: number, gain: number, freq: number) => {
        // 轴体咔嗒：一小段衰减噪声过带通
        const len = Math.floor(0.025 * a.sampleRate), buf = a.createBuffer(1, len, a.sampleRate), ch = buf.getChannelData(0);
        for (let i = 0; i < len; i++) ch[i] = (Math.random() * 2 - 1) * Math.pow(1 - i / len, 4);
        const src = a.createBufferSource(), bp = a.createBiquadFilter(), g = a.createGain();
        src.buffer = buf; bp.type = 'bandpass'; bp.frequency.value = freq; bp.Q.value = 1.4; g.gain.value = gain;
        src.connect(bp).connect(g).connect(a.destination); src.start(at);
      };
      tick(t0, 0.22, 3400 * pitch);          // 按下
      tick(t0 + 0.1, 0.09, 4200 * pitch);    // 回弹
      // 触底的「咚」
      const o = a.createOscillator(), g = a.createGain();
      o.type = 'sine';
      o.frequency.setValueAtTime(180 * pitch, t0);
      o.frequency.exponentialRampToValueAtTime(70, t0 + 0.08);
      g.gain.setValueAtTime(0.16, t0);
      g.gain.exponentialRampToValueAtTime(0.001, t0 + 0.1);
      o.connect(g).connect(a.destination); o.start(t0); o.stop(t0 + 0.11);
    } catch { /* 无音频环境静默 */ }
  }
  // 敲一下：动画 + 屏幕回显（自主回路也走这里，但不发声）
  function strike(entry: Key, t: number, hold = 0.9) {
    entry.time = t;
    echo = entry.echo; echoUntil = t + hold;
  }
  function press(entry: Key) {
    if (still) {
      repaintScreen(ctx => paintScreenLabel(ctx, entry.echo));
      render();
    } else {
      strike(entry, now());
    }
    clack(entry.pitch);
    canvas.setAttribute('aria-label', zh ? `${entry.name} 已按下。拖动旋转，双击空白恢复构图。` : `${entry.name} pressed. Drag to rotate, double-click empty space to reset.`);
  }
  function pointerDown(event: PointerEvent) {
    lastUser = now(); loopIdx = loopSeq.length;
    touches++;
    down = { x: event.clientX, y: event.clientY, time: performance.now() };
    moved = touches > 1;
  }
  function pointerMove(event: PointerEvent) {
    if (Math.hypot(event.clientX - down.x, event.clientY - down.y) > 6) moved = true;
    hovered = event.buttons || event.pointerType !== 'mouse' ? undefined : pick(event);
    canvas.style.cursor = event.buttons ? 'grabbing' : hovered ? 'pointer' : 'grab';
  }
  function pointerUp(event: PointerEvent) {
    touches = Math.max(0, touches - 1);
    if (!moved && performance.now() - down.time < 550) {
      const entry = pick(event);
      if (entry) press(entry);
      else { if (performance.now() - lastTap < 330) reset(); lastTap = performance.now(); }
    }
  }
  function keyboard(event: KeyboardEvent) {
    lastUser = now(); loopIdx = loopSeq.length;
    const entry = keys.find(k => k.name === event.key);
    if (entry) press(entry);
    if (event.key.toLowerCase() === 'r' || event.key === 'Home') reset();
    if (['+', '=', '-'].includes(event.key)) camera.position.sub(target).multiplyScalar(event.key === '-' ? 1.1 : 0.9).add(target);
    if (event.key.startsWith('Arrow')) {
      event.preventDefault();
      const spherical = new THREE.Spherical().setFromVector3(camera.position.clone().sub(target));
      spherical.theta += event.key === 'ArrowLeft' ? 0.12 : event.key === 'ArrowRight' ? -0.12 : 0;
      const tilt = event.key === 'ArrowUp' ? -0.1 : event.key === 'ArrowDown' ? 0.1 : 0;
      spherical.phi = THREE.MathUtils.clamp(spherical.phi + tilt, controls.minPolarAngle, controls.maxPolarAngle);
      camera.position.setFromSpherical(spherical).add(target);
    }
    if (still) controls.update();
  }
  canvas.addEventListener('pointerdown', pointerDown);
  canvas.addEventListener('pointermove', pointerMove);
  canvas.addEventListener('pointerup', pointerUp);
  canvas.addEventListener('pointercancel', () => { touches = 0; moved = true; });
  canvas.addEventListener('pointerleave', () => { hovered = undefined; });
  canvas.addEventListener('keydown', keyboard);
  const resize = new ResizeObserver(() => {
    renderer.setSize(host.clientWidth, host.clientHeight);
    camera.aspect = host.clientWidth / host.clientHeight;
    camera.updateProjectionMatrix();
    reset();
    render();
  });
  resize.observe(host);
  reset();
  /* ==================== 主题 ==================== */
  // 深色底上金属更容易过曝发灰，压低曝光与环境光；浅色沿用设计稿参数
  function setTheme(light: boolean) {
    renderer.toneMappingExposure = light ? 1.05 : 0.98;
    scene.environmentIntensity = light ? lightingScale : lightingScale * 0.82;
    rim.intensity = (light ? 3 : 3.6) * lightingScale;
    render();
  }
  function render() {
    if (contextAvailable) renderer.render(scene, camera);
  }
  setTheme(!!opts.light);
  controls.addEventListener('change', () => { if (still) render(); });
  /* ==================== 渲染循环：离屏 / 隐藏时暂停 ==================== */
  let onScreen = true;
  const frame = () => {
    const t = now();
    if (assembleAt === Infinity) assembleAt = t + 0.15;
    // 自主回路：空闲时按顺序按下键帽，最后屏幕亮 ✓
    if (!still) {
      if (loopIdx >= loopSeq.length && t >= loopNext && t - lastUser > 6 && t - assembleAt > 1.6) { loopAt = t; loopIdx = 0; }
      while (loopIdx < loopSeq.length && t >= loopAt + loopIdx * loopStep) {
        const entry = keys.find(k => k.name === loopSeq[loopIdx]);
        if (entry) strike(entry, t, loopStep);
        if (++loopIdx === loopSeq.length) { checkUntil = t + 0.35 + 1.4; loopNext = t + 7.5; }
      }
    }
    updateScreen();
    // 组装：七个模块依次从上方落下、回弹咬合；滚动拆解：模块分层抬起
    explode += (explodeTarget - explode) * 0.1;
    modules.forEach((g, i) => {
      const k = THREE.MathUtils.clamp((t - assembleAt - i * 0.1) / 0.85, 0, 1);
      const drop = (1 - easeOutBack(k)) * (2.8 + i * 0.35);
      const home = homes[i];
      g.position.set(home.x * (1 + explode * 0.32), drop + explode * (0.3 + i * 0.22), home.z * (1 + explode * 0.32) + explode * 0.25);
      g.rotation.z = (1 - k) * (i % 2 ? 0.2 : -0.2);
    });
    // 视差 + 呼吸浮动
    tilt.x += (tilt.tx - tilt.x) * 0.05;
    tilt.y += (tilt.ty - tilt.y) * 0.05;
    model.rotation.set(tilt.x, tilt.y + explode * 0.35, 0);
    model.position.y = still ? 0 : Math.sin(t * 0.9) * 0.05;
    // 数据灯条：回路进行中流光
    const looping = t - loopAt < loopSeq.length * loopStep + 0.4;
    stripMat.emissiveIntensity = looping ? 2.1 + 3 * Math.abs(Math.sin((t - loopAt) * 9)) : 2.1;
    const dips = new Map<THREE.Object3D, number>();
    for (const entry of keys) {
      const elapsed = t - entry.time;
      const depth = pressDepth(elapsed);
      entry.hover += ((entry === hovered ? 1 : 0) - entry.hover) * 0.18;
      entry.group.position.y = entry.rest + explode * 0.55 + entry.hover * 0.06 * (1 - Math.min(1, Math.abs(depth) * 8)) - depth;
      if (depth > 0) dips.set(entry.base, Math.max(dips.get(entry.base) ?? 0, depth));
      // 波纹
      const ring = entry.ring, mat = ring.material as THREE.MeshBasicMaterial;
      ring.visible = !still && elapsed >= 0 && elapsed < 0.55;
      if (ring.visible) {
        const k = elapsed / 0.55;
        ring.scale.setScalar(ring.userData.s);
        ring.scale.multiplyScalar(1 + k * 0.9);
        mat.opacity = 0.85 * Math.pow(1 - k, 2);
      }
      (entry.led.material as THREE.MeshStandardMaterial).emissiveIntensity = elapsed < 0.65 ? 3.5 + 7 * Math.max(0, 1 - elapsed / 0.65) : 3.5;
    }
    // 敲击力传到底座：整个模块轻微下沉
    dips.forEach((d, base) => { base.position.y -= d * 0.22; });
    controls.update();
    render();
  };
  const sync = () => renderer.setAnimationLoop(contextAvailable && !still && onScreen && !document.hidden ? frame : null);
  function changeMotion(event: MediaQueryListEvent) {
    still = event.matches;
    controls.enableDamping = !still;
    if (still) {
      assembleAt = -100;
      explode = explodeTarget = 0;
      tilt.x = tilt.y = tilt.tx = tilt.ty = 0;
      loopAt = checkUntil = echoUntil = -100;
      loopIdx = loopSeq.length;
      for (const entry of keys) {
        entry.time = -100;
        entry.hover = 0;
        entry.group.position.y = entry.rest;
        entry.ring.visible = false;
        (entry.led.material as THREE.MeshStandardMaterial).emissiveIntensity = 3.5;
      }
      modules.forEach((g, i) => { g.position.copy(homes[i]); g.rotation.z = 0; });
      model.rotation.set(0, 0, 0);
      model.position.y = 0;
      stripMat.emissiveIntensity = 2.1;
      repaintScreen(ctx => paintScreenLabel(ctx, 'Ac'));
      lastScreenStep = -1;
      render();
    }
    sync();
  }
  function contextLost(event: Event) {
    event.preventDefault();
    contextAvailable = false;
    sync();
    opts.onAvailabilityChange?.(false);
  }
  function contextRestored() {
    try {
      environment.dispose();
      pmrem.dispose();
      pmrem = new THREE.PMREMGenerator(renderer);
      environment = makeEnvironment();
      scene.environment = environment.texture;
      renderer.render(scene, camera);
      contextAvailable = true;
      sync();
      opts.onAvailabilityChange?.(true);
    } catch (error) { console.warn('AtomCode 3D', error); }
  }
  motionPreference.addEventListener('change', changeMotion);
  canvas.addEventListener('webglcontextlost', contextLost);
  canvas.addEventListener('webglcontextrestored', contextRestored);
  const seen = new IntersectionObserver(entries => { onScreen = entries[0].isIntersecting; sync(); });
  seen.observe(host);
  document.addEventListener('visibilitychange', sync);
  sync();
  const destroy = () => {
    renderer.setAnimationLoop(null);
    seen.disconnect();
    document.removeEventListener('visibilitychange', sync);
    window.removeEventListener('pointermove', pointerTilt);
    motionPreference.removeEventListener('change', changeMotion);
    canvas.removeEventListener('webglcontextlost', contextLost);
    canvas.removeEventListener('webglcontextrestored', contextRestored);
    resize.disconnect();
    controls.dispose();
    scene.traverse(object => {
      if (object instanceof THREE.Mesh || object instanceof THREE.Line) {
        object.geometry.dispose();
        const materials = Array.isArray(object.material) ? object.material : [object.material];
        materials.forEach(material => { if ('map' in material) (material.map as THREE.Texture | null)?.dispose(); material.dispose(); });
      }
    });
    environment.dispose();
    pmrem.dispose();
    renderer.dispose();
    canvas.remove();
  };
  const setLang = (isZh: boolean) => { zh = isZh; canvas.setAttribute('aria-label', ariaIdle()); };
  const setExplode = (p: number) => { explodeTarget = still ? 0 : THREE.MathUtils.clamp(p, 0, 1); };
  return { setTheme, setLang, setExplode, reset, destroy };
}

