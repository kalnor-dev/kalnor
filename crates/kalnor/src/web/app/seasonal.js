// Seasonal composer canvas overlay (Winter snowdrift + tiny flickering village + Santa sleigh,
// and New Year's Eve subtle firework sparks).
// Strictly CSP-compliant: no inline styling, no external assets, respects
// prefers-reduced-motion and pauses completely when document.hidden is true.

export const SEASONAL_MODES = ["auto", "off", "winter", "new_year"];

export function resolveSeason(mode, date) {
  const m = typeof mode === "string" ? mode.trim().toLowerCase() : "auto";
  if (m === "off") {
    return "off";
  }
  if (m === "winter") {
    return "winter";
  }
  if (m === "new_year") {
    return "new_year";
  }
  const now = date instanceof Date ? date : new Date();
  const month = now.getMonth(); // 0 = Jan, 11 = Dec
  const day = now.getDate();
  if ((month === 11 && day === 31) || (month === 0 && day === 1)) {
    return "new_year";
  }
  if ((month === 11 && day >= 1 && day <= 30) || (month === 0 && day >= 2 && day <= 6)) {
    return "winter";
  }
  return "off";
}

export function shouldAnimateSeasonal(mode, date, reducedMotion, hidden) {
  const season = resolveSeason(mode, date);
  if (season === "off" || hidden) {
    return { season, animate: false, staticFrame: false };
  }
  if (reducedMotion) {
    return { season, animate: false, staticFrame: true };
  }
  return { season, animate: true, staticFrame: false };
}

function createFlakes(width, height, count) {
  const flakes = [];
  for (let i = 0; i < count; i += 1) {
    flakes.push({
      x: Math.random() * width,
      y: Math.random() * height,
      r: 0.9 + Math.random() * 1.9,
      vy: 10 + Math.random() * 18,
      vx: -4 + Math.random() * 8,
      phase: Math.random() * Math.PI * 2,
      alpha: 0.32 + Math.random() * 0.58,
    });
  }
  return flakes;
}

function createSleigh(width) {
  const dir = Math.random() < 0.75 ? 1 : -1;
  return {
    active: false,
    cooldown: 3.5 + Math.random() * 4.5,
    x: dir === 1 ? -110 : width + 110,
    y: 20 + Math.random() * 14,
    dir,
    speed: 36 + Math.random() * 14,
    bobPhase: 0,
    trail: [],
  };
}

const FIREWORK_PALETTES_DARK = [
  ["#ffe99e", "#ffbd4a", "#ff8a3d", "#fff8e1"], // warm gold
  ["#9ff0ff", "#4cc3ff", "#888bff", "#eefbff"], // electric cyan-indigo
  ["#ff9ec7", "#ff4f9a", "#ffd1e6", "#fff1f7"], // rose-magenta
  ["#b8ff85", "#5fe66f", "#f0ff99", "#f4ffe8"], // lime-emerald
  ["#ffd08a", "#ff6b6b", "#ffe99e", "#fff2e6"], // coral-gold
  ["#d2a8ff", "#9b6dff", "#88e0ff", "#f6eeff"], // violet-sky
];

const FIREWORK_PALETTES_LIGHT = [
  ["#e65100", "#ff8f00", "#ffb300", "#fb8c00"], // vivid amber-orange
  ["#0077cc", "#00a8e8", "#3b82f6", "#0284c7"], // bright azure
  ["#d81b60", "#ff4081", "#f43f5e", "#e91e63"], // festive rose
  ["#16a34a", "#22c55e", "#84cc16", "#10b981"], // crisp emerald-lime
  ["#7c3aed", "#a855f7", "#06b6d4", "#8b5cf6"], // vibrant violet-cyan
];

const SHELL_TYPES = ["chrysanthemum", "willow", "double_ring", "crackle"];

function pickPalette(isLight) {
  const list = isLight ? FIREWORK_PALETTES_LIGHT : FIREWORK_PALETTES_DARK;
  return list[Math.floor(Math.random() * list.length)];
}

function createRocket(width, height, isLight) {
  const pad = Math.min(72, width * 0.12);
  const startX = pad + Math.random() * Math.max(40, width - pad * 2);
  const targetY = height * (0.18 + Math.random() * 0.30);
  const travel = Math.max(44, height - 2 - targetY);
  const gravity = 128;
  const vy = -Math.sqrt(2 * gravity * travel) * (1.03 + Math.random() * 0.08);
  const vx = (Math.random() - 0.5) * 42;
  const palette = pickPalette(isLight);
  const shellType = SHELL_TYPES[Math.floor(Math.random() * SHELL_TYPES.length)];
  return {
    x: startX,
    y: height - 2,
    vx,
    vy,
    gravity,
    targetY,
    palette,
    shellType,
    trail: [{ x: startX, y: height - 2 }],
    age: 0,
  };
}

function spawnSphericalSparks({ cx, cy, count, baseSpeed, speedSpread, colorFn, lifeMin, lifeMax, drag, gravity, sizeMin, sizeMax, trailLen, crackle, glitter }) {
  const sparks = [];
  for (let i = 0; i < count; i += 1) {
    // 3D spherical distribution projected onto 2D canvas for realistic depth
    const z = Math.random() * 2 - 1;
    const phi = Math.random() * Math.PI * 2;
    const r = Math.sqrt(Math.max(0, 1 - z * z));
    const dx = r * Math.cos(phi);
    const dy = r * Math.sin(phi);
    const depth = 0.58 + 0.42 * (1 - Math.abs(z) * 0.5);
    const speed = (baseSpeed + Math.random() * speedSpread) * depth;
    sparks.push({
      x: cx,
      y: cy,
      vx: dx * speed,
      vy: dy * speed,
      color: colorFn(i),
      life: lifeMin + Math.random() * (lifeMax - lifeMin),
      age: 0,
      drag,
      gravity,
      size: sizeMin + Math.random() * (sizeMax - sizeMin),
      trailLen,
      trail: [{ x: cx, y: cy }],
      crackle: Boolean(crackle),
      crackleDone: false,
      glitter: Boolean(glitter),
      phase: Math.random() * Math.PI * 2,
    });
  }
  return sparks;
}

function createFireworkShell(cx, cy, palette, shellType, isLight) {
  const flash = {
    x: cx,
    y: cy,
    color: palette[0],
    age: 0,
    life: 0.24,
    smokeLife: 0.85,
    radius: 34 + Math.random() * 18,
  };
  let sparks = [];
  if (shellType === "willow") {
    const goldPalette = isLight
      ? ["#d97706", "#f59e0b", "#ea580c"]
      : ["#ffe6a3", "#ffcb6b", "#fff3d1"];
    sparks = spawnSphericalSparks({
      cx,
      cy,
      count: 38 + Math.floor(Math.random() * 15),
      baseSpeed: 28,
      speedSpread: 56,
      colorFn: (i) => goldPalette[i % goldPalette.length],
      lifeMin: 1.5,
      lifeMax: 2.2,
      drag: 2.6,
      gravity: 34,
      sizeMin: 1.0,
      sizeMax: 1.6,
      trailLen: 9,
      crackle: false,
      glitter: true,
    });
  } else if (shellType === "double_ring") {
    const altPalette = pickPalette(isLight);
    sparks = spawnSphericalSparks({
      cx,
      cy,
      count: 30 + Math.floor(Math.random() * 8),
      baseSpeed: 54,
      speedSpread: 18,
      colorFn: (i) => palette[i % palette.length],
      lifeMin: 0.95,
      lifeMax: 1.35,
      drag: 2.1,
      gravity: 26,
      sizeMin: 1.2,
      sizeMax: 1.8,
      trailLen: 6,
      crackle: false,
      glitter: false,
    }).concat(
      spawnSphericalSparks({
        cx,
        cy,
        count: 18 + Math.floor(Math.random() * 6),
        baseSpeed: 22,
        speedSpread: 14,
        colorFn: (i) => altPalette[i % altPalette.length],
        lifeMin: 0.75,
        lifeMax: 1.15,
        drag: 2.0,
        gravity: 22,
        sizeMin: 1.1,
        sizeMax: 1.7,
        trailLen: 5,
        crackle: false,
        glitter: true,
      })
    );
  } else if (shellType === "crackle") {
    sparks = spawnSphericalSparks({
      cx,
      cy,
      count: 34 + Math.floor(Math.random() * 14),
      baseSpeed: 36,
      speedSpread: 54,
      colorFn: (i) => palette[i % palette.length],
      lifeMin: 0.75,
      lifeMax: 1.15,
      drag: 2.2,
      gravity: 28,
      sizeMin: 1.2,
      sizeMax: 1.9,
      trailLen: 6,
      crackle: true,
      glitter: true,
    });
  } else {
    // chrysanthemum
    sparks = spawnSphericalSparks({
      cx,
      cy,
      count: 44 + Math.floor(Math.random() * 19),
      baseSpeed: 32,
      speedSpread: 64,
      colorFn: (i) => palette[i % palette.length],
      lifeMin: 1.0,
      lifeMax: 1.55,
      drag: 2.0,
      gravity: 28,
      sizeMin: 1.1,
      sizeMax: 1.9,
      trailLen: 8,
      crackle: false,
      glitter: false,
    });
  }
  return { flash, sparks };
}

function drawStaticFireworks(ctx, width, height, isLight) {
  const bursts = [
    { cx: width * 0.28, cy: height * 0.38, r: 30, count: 22, palette: isLight ? FIREWORK_PALETTES_LIGHT[0] : FIREWORK_PALETTES_DARK[0] },
    { cx: width * 0.56, cy: height * 0.28, r: 38, count: 28, palette: isLight ? FIREWORK_PALETTES_LIGHT[1] : FIREWORK_PALETTES_DARK[1] },
    { cx: width * 0.78, cy: height * 0.44, r: 26, count: 20, palette: isLight ? FIREWORK_PALETTES_LIGHT[2] : FIREWORK_PALETTES_DARK[2] },
  ];
  ctx.save();
  if (!isLight) {
    ctx.globalCompositeOperation = "lighter";
  }
  bursts.forEach((b, bIdx) => {
    const grad = ctx.createRadialGradient(b.cx, b.cy, 0, b.cx, b.cy, b.r * 0.9);
    grad.addColorStop(0, isLight ? "rgba(255, 220, 140, 0.25)" : "rgba(255, 245, 210, 0.45)");
    grad.addColorStop(1, "rgba(0, 0, 0, 0)");
    ctx.fillStyle = grad;
    ctx.beginPath();
    ctx.arc(b.cx, b.cy, b.r * 0.9, 0, Math.PI * 2);
    ctx.fill();

    for (let i = 0; i < b.count; i += 1) {
      const angle = (Math.PI * 2 * i) / b.count + bIdx * 0.21;
      const len = b.r * (0.58 + 0.42 * ((i * 7 + bIdx * 3) % 5) / 4);
      const ex = b.cx + Math.cos(angle) * len;
      const ey = b.cy + Math.sin(angle) * len + len * 0.14;
      const color = b.palette[i % b.palette.length];
      ctx.strokeStyle = color;
      ctx.globalAlpha = 0.7;
      ctx.lineWidth = 1.4;
      ctx.beginPath();
      ctx.moveTo(b.cx + Math.cos(angle) * len * 0.2, b.cy + Math.sin(angle) * len * 0.2);
      ctx.lineTo(ex, ey);
      ctx.stroke();

      ctx.globalAlpha = 0.95;
      ctx.fillStyle = isLight ? color : "#ffffff";
      ctx.beginPath();
      ctx.arc(ex, ey, 1.35, 0, Math.PI * 2);
      ctx.fill();
    }
  });
  ctx.globalAlpha = 1;
  ctx.globalCompositeOperation = "source-over";
  ctx.restore();
}

function drawSnowdrift(ctx, width, height, isLight) {
  const base = height;
  ctx.save();
  ctx.beginPath();
  ctx.moveTo(0, base);
  const step = 18;
  for (let x = 0; x <= width + step; x += step) {
    const wave =
      Math.sin(x * 0.028) * 2.8 +
      Math.sin(x * 0.075 + 1.3) * 1.4 +
      Math.cos(x * 0.014 + 0.5) * 1.8;
    const edgeTaper = Math.min(1, x / 28, Math.max(0, (width - x) / 28));
    const ridgeY = base - (4.5 + wave) * (0.25 + 0.75 * edgeTaper);
    ctx.lineTo(x, ridgeY);
  }
  ctx.lineTo(width, base);
  ctx.closePath();
  if (isLight) {
    ctx.save();
    ctx.shadowColor = "rgba(70, 95, 130, 0.22)";
    ctx.shadowBlur = 4;
    ctx.shadowOffsetY = -1;
    ctx.fillStyle = "rgba(255, 255, 255, 0.96)";
    ctx.fill();
    ctx.restore();
    ctx.strokeStyle = "rgba(168, 194, 222, 0.8)";
  } else {
    ctx.fillStyle = "rgba(226, 238, 252, 0.92)";
    ctx.fill();
    ctx.strokeStyle = "rgba(255, 255, 255, 0.6)";
  }
  ctx.lineWidth = 1;
  ctx.stroke();
  ctx.restore();
}

function drawVillage(ctx, width, height, timeSec, isLight) {
  if (width < 220) {
    return;
  }
  const baseY = height - 4;
  const originX = width - 122;
  const houseColor = isLight ? "#445264" : "#1c222d";
  const roofSnow = isLight ? "#ffffff" : "#e7f1fc";
  const treeColor = isLight ? "#2e634c" : "#1b332b";

  ctx.save();
  // Small pine trees flanking the village
  const trees = [
    { x: originX - 10, h: 14 },
    { x: originX + 18, h: 11 },
    { x: originX + 76, h: 15 },
    { x: originX + 94, h: 10 },
  ];
  trees.forEach((t) => {
    ctx.fillStyle = treeColor;
    ctx.beginPath();
    ctx.moveTo(t.x, baseY - t.h);
    ctx.lineTo(t.x - t.h * 0.38, baseY);
    ctx.lineTo(t.x + t.h * 0.38, baseY);
    ctx.closePath();
    ctx.fill();
    ctx.fillStyle = roofSnow;
    ctx.beginPath();
    ctx.moveTo(t.x, baseY - t.h);
    ctx.lineTo(t.x - t.h * 0.18, baseY - t.h * 0.55);
    ctx.lineTo(t.x + t.h * 0.18, baseY - t.h * 0.55);
    ctx.closePath();
    ctx.fill();
  });

  // Tiny houses with warm flickering windows and subtle chimney smoke
  const houses = [
    { x: originX, w: 16, h: 13, roof: 7, windows: [[4, 5], [10, 5]], chimney: 12 },
    { x: originX + 22, w: 20, h: 16, roof: 9, windows: [[4, 4], [12, 4], [8, 10]], chimney: 4 },
    { x: originX + 46, w: 14, h: 18, roof: 10, windows: [[5, 6], [5, 11]], chimney: 0 }, // tiny steeple
    { x: originX + 62, w: 13, h: 11, roof: 6, windows: [[5, 4]], chimney: 9 },
  ];

  houses.forEach((h, idx) => {
    const topY = baseY - h.h;
    // Chimney smoke wisps
    if (h.chimney > 0) {
      const cx = h.x + h.chimney;
      const cy = topY - h.roof * 0.55;
      ctx.fillStyle = houseColor;
      ctx.fillRect(cx - 1.2, cy - 3, 2.4, 5);
      for (let s = 0; s < 3; s += 1) {
        const p = (timeSec * 0.4 + s * 0.33 + idx * 0.2) % 1;
        const sx = cx + Math.sin(p * 4 + idx) * 2.5 + p * 4;
        const sy = cy - 4 - p * 12;
        ctx.fillStyle = isLight
          ? "rgba(120, 138, 160, " + ((1 - p) * 0.14).toFixed(2) + ")"
          : "rgba(210, 224, 240, " + ((1 - p) * 0.22).toFixed(2) + ")";
        ctx.beginPath();
        ctx.arc(sx, sy, 1.3 + p * 2.2, 0, Math.PI * 2);
        ctx.fill();
      }
    }
    // House body
    ctx.fillStyle = houseColor;
    ctx.fillRect(h.x, topY, h.w, h.h);
    // Roof triangle
    ctx.beginPath();
    ctx.moveTo(h.x - 2, topY + 0.5);
    ctx.lineTo(h.x + h.w / 2, topY - h.roof);
    ctx.lineTo(h.x + h.w + 2, topY + 0.5);
    ctx.closePath();
    ctx.fill();
    // Snow cap on roof ridge
    if (isLight) {
      ctx.strokeStyle = "rgba(120, 146, 176, 0.65)";
      ctx.lineWidth = 2.6;
      ctx.beginPath();
      ctx.moveTo(h.x - 1.5, topY);
      ctx.lineTo(h.x + h.w / 2, topY - h.roof);
      ctx.lineTo(h.x + h.w + 1.5, topY);
      ctx.stroke();
    }
    ctx.strokeStyle = roofSnow;
    ctx.lineWidth = 1.6;
    ctx.beginPath();
    ctx.moveTo(h.x - 1.5, topY);
    ctx.lineTo(h.x + h.w / 2, topY - h.roof);
    ctx.lineTo(h.x + h.w + 1.5, topY);
    ctx.stroke();

    // Warm flickering windows
    h.windows.forEach(([wx, wy], wIdx) => {
      const flicker = 0.72 + 0.28 * Math.sin(timeSec * (2.6 + idx * 0.7) + wIdx * 2.1);
      if (isLight) {
        ctx.save();
        ctx.shadowColor = "rgba(245, 152, 24, 0.5)";
        ctx.shadowBlur = 3;
        ctx.fillStyle = "rgba(245, 152, 24, " + flicker.toFixed(2) + ")";
        ctx.fillRect(h.x + wx, topY + wy, 3, 3.5);
        ctx.restore();
      } else {
        ctx.fillStyle = "rgba(255, 206, 108, " + flicker.toFixed(2) + ")";
        ctx.fillRect(h.x + wx, topY + wy, 3, 3.5);
      }
    });
  });
  ctx.restore();
}

function drawSleigh(ctx, sleigh, isLight) {
  if (!sleigh.active) {
    return;
  }
  ctx.save();
  // Subtle sparkle dust trail behind sleigh
  sleigh.trail.forEach((pt) => {
    const alpha = Math.max(0, 1 - pt.age / 1.1) * 0.55;
    ctx.fillStyle = isLight
      ? "rgba(217, 138, 12, " + alpha.toFixed(2) + ")"
      : "rgba(255, 232, 165, " + alpha.toFixed(2) + ")";
    ctx.beginPath();
    ctx.arc(pt.x, pt.y, 1.1, 0, Math.PI * 2);
    ctx.fill();
  });

  const y = sleigh.y + Math.sin(sleigh.bobPhase) * 2.5;
  ctx.translate(sleigh.x, y);
  if (sleigh.dir < 0) {
    ctx.scale(-1, 1);
  }
  const silhouette = isLight ? "#334155" : "#dce9f8";
  const accent = isLight ? "#c82333" : "#d94343";

  // Sleigh runners & body
  ctx.strokeStyle = silhouette;
  ctx.lineWidth = 1.3;
  ctx.beginPath();
  ctx.moveTo(-22, 6);
  ctx.quadraticCurveTo(-12, 8, -2, 6);
  ctx.quadraticCurveTo(2, 5, 3, 2);
  ctx.stroke();

  ctx.fillStyle = accent;
  ctx.beginPath();
  ctx.moveTo(-20, 4);
  ctx.lineTo(-19, -2);
  ctx.lineTo(-9, -1);
  ctx.lineTo(-4, 4);
  ctx.closePath();
  ctx.fill();

  // Tiny Santa hat silhouette
  ctx.fillStyle = silhouette;
  ctx.beginPath();
  ctx.arc(-13, -4, 2.2, 0, Math.PI * 2);
  ctx.fill();

  // Reins line to reindeer
  ctx.strokeStyle = isLight ? "rgba(60, 75, 95, 0.5)" : "rgba(220, 234, 248, 0.45)";
  ctx.lineWidth = 0.7;
  ctx.beginPath();
  ctx.moveTo(-4, 0);
  ctx.lineTo(36, -1);
  ctx.stroke();

  // Three tiny leaping reindeer
  [10, 22, 34].forEach((rx, idx) => {
    const leap = Math.sin(sleigh.bobPhase * 2 + idx * 1.1) * 1.4;
    ctx.fillStyle = silhouette;
    ctx.fillRect(rx - 3, -1 + leap, 6, 2.6); // body
    ctx.fillRect(rx + 2, -4 + leap, 2.2, 3.2); // neck/head
    // legs
    ctx.fillRect(rx - 3, 1.5 + leap, 1.1, 3);
    ctx.fillRect(rx + 1.5, 1.5 + leap, 1.1, 3);
    // antlers
    ctx.strokeStyle = silhouette;
    ctx.lineWidth = 0.8;
    ctx.beginPath();
    ctx.moveTo(rx + 3, -4 + leap);
    ctx.lineTo(rx + 4.5, -6.5 + leap);
    ctx.stroke();
    // Rudolph red nose on lead reindeer
    if (idx === 2) {
      ctx.fillStyle = isLight ? "#e11d48" : "#ff4d5a";
      ctx.beginPath();
      ctx.arc(rx + 4.8, -2.8 + leap, 1.3, 0, Math.PI * 2);
      ctx.fill();
    }
  });
  ctx.restore();
}

export function createSeasonalController({ getMode, onHide, t }) {
  const reducedMedia =
    typeof window !== "undefined" && typeof window.matchMedia === "function"
      ? window.matchMedia("(prefers-reduced-motion: reduce)")
      : null;

  const hosts = [];
  let rafId = 0;
  let lastTs = 0;
  let currentMode = typeof getMode === "function" ? getMode() : "auto";
  let resizeObserver = null;

  function ensureCanvases() {
    if (typeof document === "undefined") {
      return;
    }
    const boxes = [
      document.querySelector("#composer .composer-box"),
      document.querySelector("#folge-form .composer-box"),
    ].filter(Boolean);

    boxes.forEach((box) => {
      if (hosts.some((h) => h.box === box)) {
        return;
      }
      box.classList.add("mit-saison-overlay");
      const canvas = document.createElement("canvas");
      canvas.className = "saison-canvas";
      canvas.ariaHidden = "true";
      box.prepend(canvas);
      const control = document.createElement("div");
      control.className = "saison-steuerung";
      control.hidden = true;
      const hideBtn = document.createElement("button");
      hideBtn.type = "button";
      hideBtn.className = "saison-verstecken";
      hideBtn.dataset.i18n = "settings.seasonal.hide";
      hideBtn.textContent = typeof t === "function" ? t("settings.seasonal.hide", "Hide event") : "Hide event";
      hideBtn.addEventListener("click", () => {
        if (typeof onHide === "function") {
          onHide();
        } else {
          currentMode = "off";
          sync();
        }
      });
      control.appendChild(hideBtn);
      box.appendChild(control);
      const entry = {
        box,
        canvas,
        control,
        ctx: canvas.getContext("2d"),
        width: 0,
        height: 76,
        flakes: [],
        sleigh: createSleigh(480),
        rockets: [],
        flashes: [],
        sparks: [],
        salvoQueue: [],
        fireworkCooldown: 0.25,
      };
      hosts.push(entry);
      if (resizeObserver) {
        resizeObserver.observe(box);
      }
    });
  }

  function syncCanvasSize(entry) {
    const rect = entry.box.getBoundingClientRect();
    const cssW = Math.max(0, Math.round(rect.width));
    const cssH = Math.max(76, Math.round(entry.canvas.clientHeight || 76));
    if (cssW === 0) {
      entry.width = 0;
      return;
    }
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    const targetW = Math.round(cssW * dpr);
    const targetH = Math.round(cssH * dpr);
    const prevH = entry.height;
    entry.width = cssW;
    entry.height = cssH;
    if (entry.canvas.width !== targetW || entry.canvas.height !== targetH || entry.flakes.length === 0) {
      entry.canvas.width = targetW;
      entry.canvas.height = targetH;
      entry.flakes = createFlakes(cssW, cssH, Math.min(72, Math.max(24, Math.round(cssW / 12))));
      if (!entry.sleigh.active) {
        entry.sleigh = createSleigh(cssW);
      }
      if (entry.rockets.length > 0 && prevH !== cssH) {
        entry.rockets = [];
        entry.flashes = [];
      }
    }
  }

  function isLightTheme() {
    return document.documentElement.dataset.resolvedTheme === "light";
  }

  function renderFrame(entry, dt, timeSec, season, staticOnly) {
    syncCanvasSize(entry);
    const ctx = entry.ctx;
    if (!ctx || entry.width <= 0) {
      return;
    }
    const dpr = entry.canvas.width / entry.width;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, entry.width, entry.height);
    const light = isLightTheme();

    if (season === "winter") {
      // Falling snow
      for (const f of entry.flakes) {
        if (!staticOnly) {
          f.y += f.vy * dt;
          f.x += (f.vx + Math.sin(timeSec * 1.1 + f.phase) * 7) * dt;
          if (f.y > entry.height - 4) {
            f.y = -4;
            f.x = Math.random() * entry.width;
          }
          if (f.x < -4) f.x = entry.width + 4;
          if (f.x > entry.width + 4) f.x = -4;
        }
        if (light) {
          ctx.fillStyle = "rgba(122, 156, 194, " + (f.alpha * 0.45).toFixed(2) + ")";
          ctx.beginPath();
          ctx.arc(f.x, f.y, f.r + 0.7, 0, Math.PI * 2);
          ctx.fill();
          ctx.fillStyle = "rgba(255, 255, 255, " + f.alpha.toFixed(2) + ")";
          ctx.beginPath();
          ctx.arc(f.x, f.y, f.r, 0, Math.PI * 2);
          ctx.fill();
        } else {
          ctx.fillStyle = "rgba(240, 247, 255, " + f.alpha.toFixed(2) + ")";
          ctx.beginPath();
          ctx.arc(f.x, f.y, f.r, 0, Math.PI * 2);
          ctx.fill();
        }
      }

      // Santa sleigh gliding occasionally across the top
      if (!staticOnly) {
        const s = entry.sleigh;
        if (!s.active) {
          s.cooldown -= dt;
          if (s.cooldown <= 0 && entry.width >= 260) {
            s.active = true;
            s.dir = Math.random() < 0.75 ? 1 : -1;
            s.x = s.dir === 1 ? -90 : entry.width + 90;
            s.y = 18 + Math.random() * 14;
            s.trail = [];
          }
        } else {
          s.x += s.dir * s.speed * dt;
          s.bobPhase += dt * 3.4;
          if (Math.random() < 0.45) {
            s.trail.push({
              x: s.x - s.dir * 20,
              y: s.y + Math.sin(s.bobPhase) * 2.5 + (Math.random() - 0.5) * 4,
              age: 0,
            });
          }
          s.trail.forEach((pt) => {
            pt.age += dt;
          });
          s.trail = s.trail.filter((pt) => pt.age < 1.1);
          if ((s.dir > 0 && s.x > entry.width + 120) || (s.dir < 0 && s.x < -120)) {
            s.active = false;
            s.cooldown = 16 + Math.random() * 14;
          }
        }
        drawSleigh(ctx, s, light);
      }

      drawVillage(ctx, entry.width, entry.height, timeSec, light);
      drawSnowdrift(ctx, entry.width, entry.height, light);
    } else if (season === "new_year") {
      // Twinkling night sky stars (dark mode only)
      if (!light) {
        for (let i = 0; i < 20; i += 1) {
          const sx = ((i * 97 + 23) % Math.max(1, entry.width - 20)) + 10;
          const sy = 8 + ((i * 37) % Math.max(1, Math.round(entry.height * 0.58)));
          const tw = 0.22 + 0.38 * Math.sin(timeSec * 2.2 + i * 1.7);
          ctx.fillStyle = "rgba(255, 244, 204, " + tw.toFixed(2) + ")";
          ctx.beginPath();
          ctx.arc(sx, sy, i % 4 === 0 ? 1.25 : 0.85, 0, Math.PI * 2);
          ctx.fill();
        }
      }
      if (staticOnly) {
        drawStaticFireworks(ctx, entry.width, entry.height, light);
        return;
      }

      // Schedule frequent single rockets and occasional 2-3 rocket salvos
      entry.fireworkCooldown -= dt;
      if (entry.fireworkCooldown <= 0 && entry.rockets.length < 10) {
        const salvo = Math.random() < 0.34 ? 2 + (Math.random() < 0.35 ? 1 : 0) : 1;
        entry.rockets.push(createRocket(entry.width, entry.height, light));
        for (let s = 1; s < salvo; s += 1) {
          entry.salvoQueue.push(s * (0.15 + Math.random() * 0.17));
        }
        entry.fireworkCooldown = 0.45 + Math.random() * 0.9;
      }
      if (entry.salvoQueue.length > 0) {
        const remaining = [];
        for (const wait of entry.salvoQueue) {
          const next = wait - dt;
          if (next <= 0 && entry.rockets.length < 10) {
            entry.rockets.push(createRocket(entry.width, entry.height, light));
          } else if (next > 0) {
            remaining.push(next);
          }
        }
        entry.salvoQueue = remaining;
      }

      // Update rockets & spawn shell bursts on target altitude or apex
      const aliveRockets = [];
      for (const r of entry.rockets) {
        r.age += dt;
        r.vy += r.gravity * dt;
        r.x += r.vx * dt;
        r.y += r.vy * dt;
        r.trail.push({ x: r.x, y: r.y });
        if (r.trail.length > 9) {
          r.trail.shift();
        }
        // Subtle exhaust ember trailing behind rising rocket
        if (Math.random() < 0.55 && entry.sparks.length < 420) {
          entry.sparks.push({
            x: r.x + (Math.random() - 0.5) * 2,
            y: r.y + 1,
            vx: (Math.random() - 0.5) * 16,
            vy: 14 + Math.random() * 18,
            color: light ? "#f59e0b" : "#ffd27d",
            life: 0.22 + Math.random() * 0.14,
            age: 0,
            drag: 2.5,
            gravity: 22,
            size: 0.85,
            trailLen: 2,
            trail: [{ x: r.x, y: r.y }],
            crackle: false,
            crackleDone: true,
            glitter: false,
            phase: 0,
          });
        }
        if (r.y <= r.targetY || r.vy >= 10 || r.age > 1.8) {
          const shell = createFireworkShell(r.x, r.y, r.palette, r.shellType, light);
          entry.flashes.push(shell.flash);
          if (entry.flashes.length > 10) {
            entry.flashes.splice(0, entry.flashes.length - 10);
          }
          entry.sparks.push(...shell.sparks);
          if (entry.sparks.length > 420) {
            entry.sparks.splice(0, entry.sparks.length - 420);
          }
        } else {
          aliveRockets.push(r);
        }
      }
      entry.rockets = aliveRockets;

      ctx.save();
      if (!light) {
        ctx.globalCompositeOperation = "lighter";
      }

      // Draw burst smoke wisps and luminous detonation flashes
      const aliveFlashes = [];
      for (const fl of entry.flashes) {
        fl.age += dt;
        if (fl.age < fl.smokeLife) {
          if (fl.age < fl.life) {
            const p = fl.age / fl.life;
            const alpha = (1 - p) * (1 - p) * (light ? 0.22 : 0.65);
            const grad = ctx.createRadialGradient(fl.x, fl.y, 0, fl.x, fl.y, fl.radius * (0.45 + p * 0.75));
            grad.addColorStop(0, light ? "rgba(255, 248, 224, " + alpha.toFixed(2) + ")" : "rgba(255, 250, 232, " + alpha.toFixed(2) + ")");
            grad.addColorStop(0.45, fl.color);
            grad.addColorStop(1, "rgba(0, 0, 0, 0)");
            ctx.globalAlpha = alpha;
            ctx.fillStyle = grad;
            ctx.beginPath();
            ctx.arc(fl.x, fl.y, fl.radius * (0.45 + p * 0.75), 0, Math.PI * 2);
            ctx.fill();
          }
          // Very faint expanding smoke halo (dark mode only)
          if (!light) {
            const sp = fl.age / fl.smokeLife;
            ctx.globalAlpha = (1 - sp) * 0.075;
            ctx.fillStyle = "#c8d4e6";
            ctx.beginPath();
            ctx.arc(fl.x, fl.y - sp * 4, fl.radius * (0.6 + sp * 0.85), 0, Math.PI * 2);
            ctx.fill();
          }
          aliveFlashes.push(fl);
        }
      }
      entry.flashes = aliveFlashes;

      // Draw rising rockets with tapered golden exhaust tails
      for (const r of entry.rockets) {
        if (r.trail.length > 1) {
          for (let i = 1; i < r.trail.length; i += 1) {
            const tAlpha = (i / r.trail.length) * (light ? 0.78 : 0.85);
            ctx.globalAlpha = tAlpha;
            ctx.strokeStyle = light ? "#f59e0b" : "#ffd27d";
            ctx.lineWidth = 0.7 + (i / r.trail.length) * 1.4;
            ctx.beginPath();
            ctx.moveTo(r.trail[i - 1].x, r.trail[i - 1].y);
            ctx.lineTo(r.trail[i].x, r.trail[i].y);
            ctx.stroke();
          }
        }
        ctx.globalAlpha = 1;
        ctx.fillStyle = light ? "#d97706" : "#fff7dc";
        ctx.beginPath();
        ctx.arc(r.x, r.y, 1.8, 0, Math.PI * 2);
        ctx.fill();
      }

      // Update & draw sparks with frame-rate-independent drag, tapered trails, glitter & crackle
      const nextSparks = [];
      const crackleSpawns = [];
      for (const sp of entry.sparks) {
        sp.age += dt;
        if (sp.age >= sp.life) {
          continue;
        }
        const damp = Math.exp(-sp.drag * dt);
        sp.vx *= damp;
        sp.vy = sp.vy * damp + sp.gravity * dt;
        sp.x += sp.vx * dt;
        sp.y += sp.vy * dt;
        sp.trail.push({ x: sp.x, y: sp.y });
        if (sp.trail.length > sp.trailLen) {
          sp.trail.shift();
        }
        const lifeFrac = sp.age / sp.life;
        let alpha = Math.pow(Math.max(0, 1 - lifeFrac), 1.35);
        if (sp.glitter && lifeFrac > 0.35) {
          alpha *= 0.45 + 0.55 * Math.sin(timeSec * 36 + sp.phase);
        }
        if (sp.crackle && !sp.crackleDone && lifeFrac > 0.72) {
          sp.crackleDone = true;
          const microCount = 2 + (Math.random() < 0.5 ? 1 : 0);
          for (let m = 0; m < microCount; m += 1) {
            const a = Math.random() * Math.PI * 2;
            const spd = 16 + Math.random() * 24;
            crackleSpawns.push({
              x: sp.x,
              y: sp.y,
              vx: Math.cos(a) * spd,
              vy: Math.sin(a) * spd,
              color: light ? "#f59e0b" : "#fff4cc",
              life: 0.16 + Math.random() * 0.14,
              age: 0,
              drag: 3.4,
              gravity: 18,
              size: 0.9,
              trailLen: 2,
              trail: [{ x: sp.x, y: sp.y }],
              crackle: false,
              crackleDone: true,
              glitter: true,
              phase: Math.random() * Math.PI * 2,
            });
          }
        }
        if (alpha > 0.025) {
          if (sp.trail.length > 1) {
            ctx.strokeStyle = sp.color;
            ctx.lineCap = "round";
            for (let i = 1; i < sp.trail.length; i += 1) {
              const segFrac = i / sp.trail.length;
              ctx.globalAlpha = alpha * segFrac * 0.78;
              ctx.lineWidth = Math.max(0.6, sp.size * (0.45 + segFrac * 0.75));
              ctx.beginPath();
              ctx.moveTo(sp.trail[i - 1].x, sp.trail[i - 1].y);
              ctx.lineTo(sp.trail[i].x, sp.trail[i].y);
              ctx.stroke();
            }
          }
          ctx.globalAlpha = alpha;
          ctx.fillStyle = sp.color;
          ctx.beginPath();
          ctx.arc(sp.x, sp.y, sp.size, 0, Math.PI * 2);
          ctx.fill();
          if (lifeFrac < 0.6) {
            ctx.globalAlpha = alpha * (light ? 0.75 : 0.85);
            ctx.fillStyle = light ? "#fffdf7" : "#ffffff";
            ctx.beginPath();
            ctx.arc(sp.x, sp.y, sp.size * 0.48, 0, Math.PI * 2);
            ctx.fill();
          }
        }
        nextSparks.push(sp);
      }
      if (crackleSpawns.length > 0) {
        nextSparks.push(...crackleSpawns);
        if (nextSparks.length > 420) {
          nextSparks.splice(0, nextSparks.length - 420);
        }
      }
      entry.sparks = nextSparks;
      ctx.globalAlpha = 1;
      ctx.globalCompositeOperation = "source-over";
      ctx.restore();
    }
  }

  function stopLoop() {
    if (rafId) {
      cancelAnimationFrame(rafId);
      rafId = 0;
    }
    lastTs = 0;
  }

  function clearAll() {
    hosts.forEach((entry) => {
      entry.canvas.hidden = true;
      if (entry.control) entry.control.hidden = true;
      if (entry.ctx && entry.canvas.width > 0 && entry.canvas.height > 0) {
        entry.ctx.clearRect(0, 0, entry.canvas.width, entry.canvas.height);
      }
    });
  }

  function step(ts) {
    const state = shouldAnimateSeasonal(
      currentMode,
      new Date(),
      Boolean(reducedMedia && reducedMedia.matches),
      Boolean(document.hidden)
    );
    if (!state.animate) {
      stopLoop();
      if (state.staticFrame) {
        hosts.forEach((entry) => {
          entry.canvas.hidden = false;
          if (entry.control) entry.control.hidden = false;
          renderFrame(entry, 0, 0, state.season, true);
        });
      } else if (state.season === "off") {
        clearAll();
      }
      return;
    }
    const dt = lastTs ? Math.min(0.08, Math.max(0.001, (ts - lastTs) / 1000)) : 0.016;
    lastTs = ts;
    const timeSec = ts / 1000;
    hosts.forEach((entry) => {
      entry.canvas.hidden = false;
      if (entry.control) entry.control.hidden = false;
      renderFrame(entry, dt, timeSec, state.season, false);
    });
    rafId = requestAnimationFrame(step);
  }

  function sync() {
    ensureCanvases();
    const state = shouldAnimateSeasonal(
      currentMode,
      new Date(),
      Boolean(reducedMedia && reducedMedia.matches),
      Boolean(document.hidden)
    );
    document.documentElement.dataset.seasonalActive = state.season;
    if (state.season === "off") {
      stopLoop();
      clearAll();
      return;
    }
    if (state.staticFrame) {
      stopLoop();
      hosts.forEach((entry) => {
        entry.canvas.hidden = false;
        if (entry.control) entry.control.hidden = false;
        renderFrame(entry, 0, 0, state.season, true);
      });
      return;
    }
    if (!state.animate) {
      stopLoop();
      return;
    }
    if (!rafId) {
      lastTs = 0;
      rafId = requestAnimationFrame(step);
    }
  }

  if (typeof ResizeObserver === "function") {
    resizeObserver = new ResizeObserver(() => {
      const state = shouldAnimateSeasonal(
        currentMode,
        new Date(),
        Boolean(reducedMedia && reducedMedia.matches),
        Boolean(document.hidden)
      );
      if (state.staticFrame) {
        hosts.forEach((entry) => renderFrame(entry, 0, 0, state.season, true));
      }
    });
  }

  let themeObserver = null;
  if (typeof MutationObserver === "function" && typeof document !== "undefined" && document.documentElement) {
    themeObserver = new MutationObserver(() => {
      const state = shouldAnimateSeasonal(
        currentMode,
        new Date(),
        Boolean(reducedMedia && reducedMedia.matches),
        Boolean(document.hidden)
      );
      if (state.staticFrame) {
        hosts.forEach((entry) => renderFrame(entry, 0, 0, state.season, true));
      }
    });
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ["data-resolved-theme"],
    });
  }

  if (typeof document !== "undefined") {
    document.addEventListener("visibilitychange", sync);
  }
  if (reducedMedia && typeof reducedMedia.addEventListener === "function") {
    reducedMedia.addEventListener("change", sync);
  }

  sync();

  return {
    setMode(mode) {
      currentMode = SEASONAL_MODES.includes(mode) ? mode : "auto";
      sync();
    },
    getMode() {
      return currentMode;
    },
    refresh: sync,
    destroy() {
      stopLoop();
      if (resizeObserver) {
        resizeObserver.disconnect();
      }
      if (themeObserver) {
        themeObserver.disconnect();
      }
    },
  };
}
