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

function createFireworkBurst(width, height) {
  const cx = 64 + Math.random() * Math.max(40, width - 128);
  const cy = 14 + Math.random() * Math.max(18, height * 0.48);
  const palettes = [
    ["#ffe28a", "#ffb84d", "#fff6d6"],
    ["#9ee6ff", "#5bc0ff", "#e8f8ff"],
    ["#ffb3d1", "#ff7eb3", "#ffe6f0"],
    ["#c6ff8e", "#8ee04b", "#efffdc"],
  ];
  const colors = palettes[Math.floor(Math.random() * palettes.length)];
  const count = 16 + Math.floor(Math.random() * 10);
  const sparks = [];
  for (let i = 0; i < count; i += 1) {
    const angle = (Math.PI * 2 * i) / count + (Math.random() - 0.5) * 0.2;
    const speed = 18 + Math.random() * 34;
    sparks.push({
      x: cx,
      y: cy,
      vx: Math.cos(angle) * speed,
      vy: Math.sin(angle) * speed,
      color: colors[i % colors.length],
      life: 0.9 + Math.random() * 0.65,
      age: 0,
      size: 1.1 + Math.random() * 1.1,
    });
  }
  return sparks;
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
  ctx.fillStyle = isLight ? "rgba(218, 232, 248, 0.92)" : "rgba(226, 238, 252, 0.92)";
  ctx.fill();
  ctx.strokeStyle = isLight ? "rgba(166, 192, 222, 0.65)" : "rgba(255, 255, 255, 0.6)";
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
  const houseColor = isLight ? "#4b5a6e" : "#1c222d";
  const roofSnow = isLight ? "#eef5fc" : "#e7f1fc";
  const treeColor = isLight ? "#2e5446" : "#1b332b";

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
          ? "rgba(120, 138, 160, " + ((1 - p) * 0.25).toFixed(2) + ")"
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
      ctx.fillStyle = "rgba(255, 206, 108, " + flicker.toFixed(2) + ")";
      ctx.fillRect(h.x + wx, topY + wy, 3, 3.5);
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
      ? "rgba(214, 152, 42, " + alpha.toFixed(2) + ")"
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
  const silhouette = isLight ? "#3a4658" : "#dce9f8";
  const accent = "#d94343";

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
      ctx.fillStyle = "#ff4d5a";
      ctx.beginPath();
      ctx.arc(rx + 4.8, -2.8 + leap, 1.3, 0, Math.PI * 2);
      ctx.fill();
    }
  });
  ctx.restore();
}

export function createSeasonalController({ getMode }) {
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
      const entry = {
        box,
        canvas,
        ctx: canvas.getContext("2d"),
        width: 0,
        height: 76,
        flakes: [],
        sleigh: createSleigh(480),
        sparks: [],
        fireworkCooldown: 0.4,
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
    const cssH = 76;
    if (cssW === 0) {
      entry.width = 0;
      return;
    }
    const dpr = Math.min(2, window.devicePixelRatio || 1);
    const targetW = Math.round(cssW * dpr);
    const targetH = Math.round(cssH * dpr);
    entry.width = cssW;
    entry.height = cssH;
    if (entry.canvas.width !== targetW || entry.canvas.height !== targetH || entry.flakes.length === 0) {
      entry.canvas.width = targetW;
      entry.canvas.height = targetH;
      entry.flakes = createFlakes(cssW, cssH, Math.min(72, Math.max(24, Math.round(cssW / 12))));
      if (!entry.sleigh.active) {
        entry.sleigh = createSleigh(cssW);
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
        ctx.fillStyle = light
          ? "rgba(154, 184, 218, " + f.alpha.toFixed(2) + ")"
          : "rgba(240, 247, 255, " + f.alpha.toFixed(2) + ")";
        ctx.beginPath();
        ctx.arc(f.x, f.y, f.r, 0, Math.PI * 2);
        ctx.fill();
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
      // Subtle ambient stars
      for (let i = 0; i < 12; i += 1) {
        const sx = ((i * 97 + 23) % Math.max(1, entry.width - 20)) + 10;
        const sy = 10 + ((i * 29) % 36);
        const tw = 0.25 + 0.35 * Math.sin(timeSec * 2 + i);
        ctx.fillStyle = light
          ? "rgba(180, 140, 50, " + tw.toFixed(2) + ")"
          : "rgba(255, 240, 188, " + tw.toFixed(2) + ")";
        ctx.beginPath();
        ctx.arc(sx, sy, 1, 0, Math.PI * 2);
        ctx.fill();
      }
      if (staticOnly) {
        // Draw one soft static sparkle cluster
        const staticSparks = createFireworkBurst(entry.width, entry.height);
        staticSparks.forEach((sp) => {
          ctx.fillStyle = sp.color;
          ctx.beginPath();
          ctx.arc(sp.x + sp.vx * 0.35, sp.y + sp.vy * 0.35, sp.size, 0, Math.PI * 2);
          ctx.fill();
        });
        return;
      }
      entry.fireworkCooldown -= dt;
      if (entry.fireworkCooldown <= 0) {
        entry.sparks.push(...createFireworkBurst(entry.width, entry.height));
        if (entry.sparks.length > 140) {
          entry.sparks.splice(0, entry.sparks.length - 140);
        }
        entry.fireworkCooldown = 1.6 + Math.random() * 2.2;
      }
      for (const sp of entry.sparks) {
        sp.age += dt;
        sp.x += sp.vx * dt;
        sp.y += sp.vy * dt;
        sp.vy += 26 * dt;
        sp.vx *= 0.985;
        const alpha = Math.max(0, 1 - sp.age / sp.life);
        if (alpha > 0.02) {
          ctx.globalAlpha = alpha;
          ctx.fillStyle = sp.color;
          ctx.beginPath();
          ctx.arc(sp.x, sp.y, sp.size, 0, Math.PI * 2);
          ctx.fill();
        }
      }
      ctx.globalAlpha = 1;
      entry.sparks = entry.sparks.filter((sp) => sp.age < sp.life);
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
