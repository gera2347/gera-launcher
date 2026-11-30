<script lang="ts">
  import { onDestroy, onMount } from "svelte";
  import countries from "../../assets/globe-countries.json";
  import { api } from "../api";
  import type { ServerEntry, ServerLocation, ServerStatus } from "../types";
  import Button from "./Button.svelte";
  import Icon from "./Icon.svelte";

  type Located = ServerLocation | null | "loading";
  type Point = { x: number; y: number; z: number };
  type ProjectedServer = { id: string; x: number; y: number; servers: ServerEntry[] };

  let {
    servers,
    statuses,
    locations,
    accent,
    theme,
    onconnect,
    onrefresh,
    onlocate,
  }: {
    servers: ServerEntry[];
    statuses: Record<string, ServerStatus | "loading">;
    locations: Record<string, Located>;
    accent: string;
    theme: string;
    onconnect: (server: ServerEntry) => void;
    onrefresh: (server: ServerEntry) => void;
    onlocate: (server: ServerEntry) => void;
  } = $props();

  let canvas: HTMLCanvasElement;
  let frame = 0;
  let observer: ResizeObserver | null = null;
  let yaw = -0.35;
  let pitch = 0.08;
  let zoom = 1;
  let dragging = false;
  let lastX = 0;
  let lastY = 0;
  let velocityX = 0;
  let velocityY = 0;
  let selectedId = $state<string | null>(null);
  let hoveredId: string | null = null;
  let search = $state("");
  let projected: ProjectedServer[] = [];
  let dpr = 1;
  let width = 0;
  let height = 0;
  let targetZoom = 1;
  let intro = 0;
  let lastInteraction = 0;
  let lastFrame = 0;
  let lastDraw = 0;
  let reducedMotion = false;
  let paletteKey = "";
  let palette = {
    oceanLight: "#25232a",
    oceanDark: "#1b191f",
    land: "#c9c4d0",
    marker: "#c9c4d0",
    onSurface: "#f4eff7",
  };

  const visibleServers = $derived.by(() => {
    const query = search.trim().toLowerCase();
    if (!query) return servers;
    return servers.filter((server) =>
      `${server.name} ${server.host}:${server.port} ${locations[server.id] && locations[server.id] !== "loading" ? (locations[server.id] as ServerLocation | null)?.country ?? "" : ""}`
        .toLowerCase()
        .includes(query),
    );
  });
  const selected = $derived(servers.find((server) => server.id === selectedId) ?? null);
  const selectedLocation = $derived(selected ? locations[selected.id] : null);
  const selectedGroup = $derived(
    selectedId ? projected.find((marker) => marker.servers.some((server) => server.id === selectedId)) ?? null : null,
  );
  const locatedCount = $derived(
    servers.filter((server) => {
      const loc = locations[server.id];
      return loc && loc !== "loading" && loc.latitude != null && loc.longitude != null;
    }).length,
  );

  function cssColor(name: string, fallback: string): string {
    const value = getComputedStyle(canvas).getPropertyValue(name).trim();
    return value || fallback;
  }

  function resize() {
    if (!canvas) return;
    const rect = canvas.getBoundingClientRect();
    if (rect.width < 1 || rect.height < 1) return;
    dpr = Math.min(window.devicePixelRatio || 1, 1.5);
    width = rect.width;
    height = rect.height;
    const pixelWidth = Math.round(width * dpr);
    const pixelHeight = Math.round(height * dpr);
    if (canvas.width !== pixelWidth || canvas.height !== pixelHeight) {
      canvas.width = pixelWidth;
      canvas.height = pixelHeight;
    }
  }

  function readPalette() {
    if (!canvas) return;
    const key = `${theme}|${accent}`;
    if (key === paletteKey) return;
    paletteKey = key;
    palette = {
      oceanLight: cssColor("--surface-container-high", "#25232a"),
      oceanDark: cssColor("--surface-container-low", "#1b191f"),
      land: cssColor("--primary", accent),
      marker: cssColor("--primary", accent),
      onSurface: cssColor("--on-surface", "#f4eff7"),
    };
  }

  function project(lon: number, lat: number, cx: number, cy: number, radius: number): Point {
    const lambda = (lon * Math.PI) / 180 - yaw;
    const phi = (lat * Math.PI) / 180;
    const cp = Math.cos(pitch);
    const sp = Math.sin(pitch);
    const cl = Math.cos(phi);
    const sl = Math.sin(phi);
    const x = cl * Math.sin(lambda);
    const y = sl * cp - cl * Math.cos(lambda) * sp;
    const z = sl * sp + cl * Math.cos(lambda) * cp;
    return { x: cx + radius * x, y: cy - radius * y, z };
  }

  function polygonRings(geometry: { type: string; coordinates: unknown }): number[][][][] {
    if (geometry.type === "Polygon") return [geometry.coordinates as number[][][]];
    if (geometry.type === "MultiPolygon") return geometry.coordinates as number[][][][];
    return [];
  }

  function drawBoundary(
    ctx: CanvasRenderingContext2D,
    ring: number[][],
    cx: number,
    cy: number,
    radius: number,
  ) {
    if (ring.length < 2) return;
    ctx.beginPath();
    let started = false;
    for (let i = 1; i < ring.length; i += 1) {
      const from = ring[i - 1];
      const to = ring[i];
      let deltaLon = to[0] - from[0];
      if (deltaLon > 180) deltaLon -= 360;
      if (deltaLon < -180) deltaLon += 360;
      const deltaLat = to[1] - from[1];
      const steps = Math.max(1, Math.ceil(Math.max(Math.abs(deltaLon), Math.abs(deltaLat)) / 4));
      for (let step = 0; step <= steps; step += 1) {
        const t = step / steps;
        let lon = from[0] + deltaLon * t;
        if (lon > 180) lon -= 360;
        if (lon < -180) lon += 360;
        const p = project(lon, from[1] + deltaLat * t, cx, cy, radius);
        if (p.z > 0.002) {
          if (!started) {
            ctx.moveTo(p.x, p.y);
            started = true;
          } else {
            ctx.lineTo(p.x, p.y);
          }
        } else if (started) {
          ctx.stroke();
          ctx.beginPath();
          started = false;
        }
      }
    }
    if (started) ctx.stroke();
  }

  function groupMarkers(cx: number, cy: number, radius: number): ProjectedServer[] {
    const groups: ProjectedServer[] = [];
    for (const server of visibleServers) {
      const location = locations[server.id];
      if (!location || location === "loading" || location.latitude == null || location.longitude == null) continue;
      const point = project(location.longitude, location.latitude, cx, cy, radius);
      if (point.z <= 0) continue;
      const existing = groups.find((group) => Math.hypot(group.x - point.x, group.y - point.y) < 19);
      if (existing) existing.servers.push(server);
      else groups.push({ id: server.id, x: point.x, y: point.y, servers: [server] });
    }
    return groups;
  }

  function draw(time: number) {
    if (!canvas || width < 1 || height < 1) return;
    readPalette();
    const ctx = canvas.getContext("2d");
    if (!ctx) return;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, width, height);
    const cx = width / 2;
    const cy = height / 2;
    const radius = Math.min(width * 0.43, height * 0.43) * zoom;
    const scale = reducedMotion ? 1 : 0.94 + intro * 0.06;

    ctx.save();
    ctx.globalAlpha = reducedMotion ? 1 : intro;
    ctx.translate(cx, cy);
    ctx.scale(scale, scale);
    ctx.translate(-cx, -cy);

    const halo = ctx.createRadialGradient(cx, cy, radius * 0.96, cx, cy, radius * 1.1);
    halo.addColorStop(0, `${palette.marker}18`);
    halo.addColorStop(1, `${palette.marker}00`);
    ctx.fillStyle = halo;
    ctx.beginPath();
    ctx.arc(cx, cy, radius * 1.1, 0, Math.PI * 2);
    ctx.fill();

    ctx.save();
    ctx.beginPath();
    ctx.arc(cx, cy, radius, 0, Math.PI * 2);
    ctx.clip();
    const ocean = ctx.createRadialGradient(
      cx - radius * 0.28,
      cy - radius * 0.32,
      radius * 0.06,
      cx,
      cy,
      radius,
    );
    ocean.addColorStop(0, palette.oceanLight);
    ocean.addColorStop(1, palette.oceanDark);
    ctx.fillStyle = ocean;
    ctx.fillRect(cx - radius, cy - radius, radius * 2, radius * 2);

    ctx.strokeStyle = palette.land;
    ctx.lineWidth = 0.9;
    ctx.lineJoin = "round";
    ctx.lineCap = "round";
    for (const feature of countries.features) {
      for (const polygon of polygonRings(feature.geometry)) {
        for (const ring of polygon) drawBoundary(ctx, ring, cx, cy, radius);
      }
    }
    ctx.restore();

    projected = groupMarkers(cx, cy, radius);
    for (const marker of projected) {
      const active = marker.servers.some((server) => server.id === selectedId);
      const hovered = marker.servers.some((server) => server.id === hoveredId);
      const size = marker.servers.length > 1 ? 7 : 5.5;
      const pulse = reducedMotion ? 0 : (Math.sin(time * 0.004 + marker.x * 0.02) + 1) / 2;
      ctx.beginPath();
      ctx.arc(marker.x, marker.y, size + 3 + pulse * 3 + (active || hovered ? 2 : 0), 0, Math.PI * 2);
      ctx.fillStyle = `${palette.marker}${active || hovered ? "55" : "30"}`;
      ctx.fill();
      ctx.beginPath();
      ctx.arc(marker.x, marker.y, size, 0, Math.PI * 2);
      ctx.fillStyle = palette.marker;
      ctx.fill();
      ctx.lineWidth = active ? 2.5 : 1.4;
      ctx.strokeStyle = palette.onSurface;
      ctx.stroke();
      if (marker.servers.length > 1) {
        ctx.fillStyle = palette.onSurface;
        ctx.font = "600 9px sans-serif";
        ctx.textAlign = "center";
        ctx.textBaseline = "middle";
        ctx.fillText(String(marker.servers.length), marker.x, marker.y + 0.5);
      }
    }
    ctx.restore();
  }

  function animate(time: number) {
    const dt = Math.min(40, time - (lastFrame || time));
    lastFrame = time;

    if (document.visibilityState !== "hidden") {
      if (!dragging) {
        const step = dt / 16.667;
        if (Math.abs(velocityX) >= 0.0002 || Math.abs(velocityY) >= 0.0002) {
          yaw += velocityX * step;
          pitch = Math.max(-1.45, Math.min(1.45, pitch + velocityY * step));
          const decay = Math.pow(0.92, step);
          velocityX *= decay;
          velocityY *= decay;
        } else if (!reducedMotion && time - lastInteraction > 2200) {
          yaw += dt * 0.000012;
        }
        zoom += (targetZoom - zoom) * Math.min(1, dt * 0.012);
      }

      if (intro < 1) intro = Math.min(1, intro + dt / 650);
      const active = dragging
        || intro < 1
        || Math.abs(velocityX) >= 0.0002
        || Math.abs(velocityY) >= 0.0002
        || Math.abs(targetZoom - zoom) > 0.001;
      if (time - lastDraw >= (active ? 16 : 32)) {
        draw(time);
        lastDraw = time;
      }
    }

    frame = requestAnimationFrame(animate);
  }

  function pointerDown(event: PointerEvent) {
    if (event.button !== 0) return;
    dragging = true;
    lastInteraction = performance.now();
    lastX = event.clientX;
    lastY = event.clientY;
    velocityX = 0;
    velocityY = 0;
    canvas.setPointerCapture(event.pointerId);
  }

  function pointerMove(event: PointerEvent) {
    if (!dragging) {
      const rect = canvas.getBoundingClientRect();
      const x = event.clientX - rect.left;
      const y = event.clientY - rect.top;
      const hit = projected.find((marker) => Math.hypot(marker.x - x, marker.y - y) < 14);
      hoveredId = hit?.id ?? null;
      canvas.style.cursor = hit ? "pointer" : "grab";
      return;
    }
    const dx = event.clientX - lastX;
    const dy = event.clientY - lastY;
    lastX = event.clientX;
    lastY = event.clientY;
    lastInteraction = performance.now();
    const radius = Math.max(140, Math.min(width, height) * 0.43 * zoom);
    velocityX = -dx / radius;
    velocityY = dy / radius;
    yaw += velocityX;
    pitch = Math.max(-1.45, Math.min(1.45, pitch + velocityY));
  }

  function pointerUp(event: PointerEvent) {
    if (!dragging) return;
    dragging = false;
    lastInteraction = performance.now();
    if (canvas.hasPointerCapture(event.pointerId)) canvas.releasePointerCapture(event.pointerId);
  }

  function clickCanvas(event: MouseEvent) {
    if (Math.abs(velocityX) + Math.abs(velocityY) > 0.02) return;
    const rect = canvas.getBoundingClientRect();
    const x = event.clientX - rect.left;
    const y = event.clientY - rect.top;
    const hit = projected.find((marker) => Math.hypot(marker.x - x, marker.y - y) < 15);
    if (hit) selectedId = hit.servers[0].id;
  }

  function wheel(event: WheelEvent) {
    event.preventDefault();
    lastInteraction = performance.now();
    targetZoom = Math.max(0.72, Math.min(1.85, targetZoom * (event.deltaY < 0 ? 1.08 : 0.92)));
  }

  function onlineText(server: ServerEntry): string {
    const status = statuses[server.id];
    if (!status) return "Статус не проверен";
    if (status === "loading") return "Проверяем сервер…";
    if (!status.online) return "Офлайн";
    if (status.onlinePlayers == null) return "Онлайн";
    return `${status.onlinePlayers}${status.maxPlayers == null ? "" : ` / ${status.maxPlayers}`} игроков`;
  }

  function isOnline(server: ServerEntry): boolean {
    const status = statuses[server.id];
    return !!status && status !== "loading" && status.online;
  }

  function locationText(location: Located): string {
    if (location === "loading") return "Определяем приблизительное расположение…";
    if (!location) return "Местоположение не определено";
    return [location.city, location.country].filter(Boolean).join(", ") || "Страна не указана в базе";
  }

  onMount(() => {
    reducedMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
    intro = reducedMotion ? 1 : 0;
    lastInteraction = performance.now();
    resize();
    readPalette();
    observer = new ResizeObserver(resize);
    observer.observe(canvas);
    frame = requestAnimationFrame(animate);
  });

  $effect(() => {
    servers;
    statuses;
    locations;
    accent;
    theme;
    selectedId;
    search;
    readPalette();
  });

  onDestroy(() => {
    observer?.disconnect();
    if (frame) cancelAnimationFrame(frame);
  });
</script>

<div class="globe-layout">
  <section class="globe-card" aria-label="Интерактивный глобус серверов">
    <div class="globe-heading">
      <div>
        <h3>Карта серверов</h3>
        <p>{locatedCount} из {servers.length} серверов на глобусе · расположение приблизительное</p>
      </div>
      <span class="globe-hint"><Icon name="drag" size={15} /> Перетаскивай · колесо — масштаб</span>
    </div>
    <div class="globe-canvas-wrap">
      <canvas
        bind:this={canvas}
        aria-label="Глобус с географическими границами стран и маркерами серверов"
        onpointerdown={pointerDown}
        onpointermove={pointerMove}
        onpointerup={pointerUp}
        onpointercancel={pointerUp}
        onclick={clickCanvas}
        onwheel={wheel}
      ></canvas>
      {#if !locatedCount}
        <div class="globe-empty">Пока нет серверов с определённым местоположением</div>
      {/if}
      {#if selected}
        {@const loc = selectedLocation as Located}
        <aside class="server-popover">
          <button class="close" type="button" aria-label="Закрыть карточку" onclick={() => (selectedId = null)}>×</button>
          <div class="server-title">
            <span class="marker-dot" style="--marker: var(--primary)"></span>
            <div><strong>{selected.name}</strong><span class="mono">{selected.host}:{selected.port}</span></div>
          </div>
          <p class="location">{locationText(loc)}</p>
          {#if !loc}
            <button class="geo-retry" type="button" onclick={() => onlocate(selected)}>Повторить определение</button>
          {/if}
          {#if loc && loc !== "loading"}
            <div class="resolved-info"><span>Публичный IP</span><strong class="mono">{loc.ip}</strong></div>
            {#if loc.resolvedHost.toLowerCase() !== selected.host.toLowerCase() || loc.resolvedPort !== selected.port}
              <div class="resolved-info"><span>Адрес после SRV</span><strong class="mono">{loc.resolvedHost}:{loc.resolvedPort}</strong></div>
            {/if}
            <p class="approx-note">DB-IP City Lite · примерные координаты · CC BY 4.0</p>
          {/if}
          {#if selectedGroup && selectedGroup.servers.length > 1}
            <div class="cluster-choices">
              <small>В этой точке несколько серверов</small>
              {#each selectedGroup.servers as groupedServer (groupedServer.id)}
                <button type="button" class:active={groupedServer.id === selected.id} onclick={() => (selectedId = groupedServer.id)}>
                  <span>{groupedServer.name}</span><span class="mono">:{groupedServer.port}</span>
                </button>
              {/each}
            </div>
          {/if}
          <div class="status-line">
            <span class:online={isOnline(selected)}></span>
            {onlineText(selected)}
          </div>
          <div class="popover-actions">
            <Button size="sm" icon="play" onclick={() => onconnect(selected)}>Подключиться</Button>
            <button class="refresh" type="button" title="Обновить статус" onclick={() => onrefresh(selected)}><Icon name="refresh" size={16} /></button>
          </div>
        </aside>
      {/if}
    </div>
    <div class="map-attribution">
      <span>Границы стран: Natural Earth, public domain · Геоданные: DB-IP City Lite, CC BY 4.0</span>
      <button type="button" onclick={() => api.openUrl("https://db-ip.com/db/download/ip-to-city-lite")}>Источник и лицензия</button>
    </div>
  </section>

  <aside class="server-rail">
    <label class="search-box">
      <Icon name="search" size={17} />
      <input bind:value={search} placeholder="Найти сервер" aria-label="Найти сервер" />
    </label>
    <div class="rail-title"><strong>Серверы</strong><span>{visibleServers.length}</span></div>
    <div class="rail-list">
      {#each visibleServers as server (server.id)}
        {@const loc = locations[server.id]}
        {@const status = statuses[server.id]}
        <button type="button" class="rail-server" class:selected={selectedId === server.id} onclick={() => (selectedId = server.id)}>
          <span class="rail-dot" style="--marker: var(--primary)"></span>
          <span class="rail-copy"><strong>{server.name}</strong><small class="mono">{server.host}:{server.port}</small><small>{locationText(loc ?? null)}</small></span>
          <span class="online-dot" class:online={status && status !== "loading" && status.online} title={status === "loading" ? "Проверяется" : status?.online ? "Онлайн" : "Офлайн"}></span>
        </button>
      {/each}
      {#if visibleServers.length === 0}<p class="rail-empty">Серверы не найдены.</p>{/if}
    </div>
    <p class="rail-footnote">GeoIP определяет примерный регион публичного IP. Это не точное расположение оборудования.</p>
  </aside>
</div>

<style>
  .globe-layout { display:grid; grid-template-columns:minmax(0,1fr) 260px; gap:16px; align-items:stretch; }
  .globe-card,.server-rail { min-width:0; border-radius:var(--shape-xl); background:var(--surface-container); padding:18px; }
  .globe-card { display:flex; flex-direction:column; }
  .globe-heading { display:flex; align-items:flex-start; justify-content:space-between; gap:12px; margin-bottom:10px; }
  .globe-heading h3 { margin:0; font-size:17px; }
  .globe-heading p { margin:4px 0 0; color:var(--on-surface-variant); font-size:12px; }
  .globe-hint { display:flex; align-items:center; gap:5px; color:var(--on-surface-variant); font-size:11px; white-space:nowrap; }
  .globe-canvas-wrap { position:relative; width:100%; min-height:390px; height:min(56vh,560px); overflow:hidden; border-radius:var(--shape-lg); background:var(--surface-container-low); }
  canvas { display:block; width:100%; height:100%; touch-action:none; cursor:grab; }
  canvas:active { cursor:grabbing; }
  .globe-empty { position:absolute; bottom:14px; left:50%; transform:translateX(-50%); padding:7px 11px; border-radius:var(--shape-full); background:var(--surface-container-high); color:var(--on-surface-variant); font-size:11px; white-space:nowrap; pointer-events:none; }
  .server-popover { position:absolute; right:12px; bottom:12px; width:min(286px,calc(100% - 24px)); padding:15px; border:1px solid var(--outline-variant); border-radius:var(--shape-lg); background:var(--surface-container-high); box-shadow:var(--elevation-2); }
  .close { position:absolute; top:6px; right:8px; width:28px; height:28px; border:0; background:transparent; color:var(--on-surface-variant); font-size:22px; cursor:pointer; }
  .server-title { display:flex; align-items:center; gap:10px; padding-right:22px; }
  .server-title>div,.rail-copy { min-width:0; display:flex; flex-direction:column; gap:3px; }
  .server-title strong { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; font-size:14px; }
  .server-title .mono { overflow:hidden; text-overflow:ellipsis; color:var(--on-surface-variant); font-size:11px; }
  .marker-dot,.rail-dot { flex:0 0 auto; width:12px; height:12px; border-radius:50%; background:var(--marker); box-shadow:0 0 0 4px color-mix(in srgb,var(--marker) 22%,transparent); }
  .location { margin:13px 0 4px; font-size:13px; }
  .approx-note { margin:0; color:var(--on-surface-variant); font-size:10.5px; }
  .geo-retry { padding:0; border:0; background:transparent; color:var(--primary); font:inherit; font-size:10px; cursor:pointer; text-align:left; }
  .resolved-info { display:flex; justify-content:space-between; gap:10px; margin-top:6px; color:var(--on-surface-variant); font-size:10px; }
  .resolved-info strong { overflow:hidden; text-overflow:ellipsis; color:var(--on-surface); font-weight:500; }
  .cluster-choices { display:flex; flex-direction:column; gap:3px; margin-top:10px; padding-top:8px; border-top:1px solid var(--outline-variant); }
  .cluster-choices small { margin-bottom:3px; color:var(--on-surface-variant); font-size:10px; }
  .cluster-choices button { display:flex; justify-content:space-between; gap:8px; padding:5px 7px; border:0; border-radius:var(--shape-sm); background:transparent; color:var(--on-surface); text-align:left; font-size:10px; cursor:pointer; }
  .cluster-choices button:hover,.cluster-choices button.active { background:var(--surface-container-highest); }
  .status-line { display:flex; align-items:center; gap:7px; margin-top:12px; color:var(--on-surface-variant); font-size:11px; }
  .status-line>span,.online-dot { width:8px; height:8px; border-radius:50%; background:var(--error); }
  .status-line>span.online,.online-dot.online { background:var(--tertiary); }
  .popover-actions { display:flex; align-items:center; gap:8px; margin-top:12px; }
  .refresh { display:grid; place-items:center; width:34px; height:34px; border:0; border-radius:50%; background:var(--surface-container-highest); color:var(--on-surface); cursor:pointer; }
  .map-attribution { display:flex; justify-content:space-between; gap:8px; margin-top:9px; color:var(--on-surface-variant); font-size:10px; }
  .map-attribution button { padding:0; border:0; background:transparent; color:var(--primary); font:inherit; white-space:nowrap; cursor:pointer; }
  .server-rail { display:flex; flex-direction:column; max-height:calc(min(56vh,560px) + 84px); }
  .search-box { display:flex; align-items:center; gap:8px; padding:9px 11px; border-radius:var(--shape-full); background:var(--surface-container-highest); color:var(--on-surface-variant); }
  .search-box input { min-width:0; width:100%; border:0; outline:0; background:transparent; color:var(--on-surface); font:inherit; font-size:12px; }
  .rail-title { display:flex; justify-content:space-between; align-items:center; margin:16px 2px 8px; font-size:13px; }
  .rail-title span { padding:3px 8px; border-radius:var(--shape-full); background:var(--surface-container-highest); color:var(--on-surface-variant); font-size:11px; }
  .rail-list { overflow:auto; min-height:0; display:flex; flex-direction:column; gap:5px; }
  .rail-server { width:100%; display:flex; align-items:flex-start; gap:10px; padding:10px 8px; border:1px solid transparent; border-radius:var(--shape-md); background:transparent; color:var(--on-surface); text-align:left; cursor:pointer; }
  .rail-server:hover,.rail-server.selected { background:var(--surface-container-highest); }
  .rail-server.selected { border-color:var(--primary); }
  .rail-dot { width:9px; height:9px; margin:4px 0 0 2px; box-shadow:none; }
  .rail-copy { flex:1; }
  .rail-copy strong { font-size:12px; overflow:hidden; white-space:nowrap; text-overflow:ellipsis; }
  .rail-copy small { font-size:10px; color:var(--on-surface-variant); overflow:hidden; white-space:nowrap; text-overflow:ellipsis; }
  .online-dot { flex:0 0 auto; width:7px; height:7px; margin-top:4px; opacity:.55; }
  .rail-empty { color:var(--on-surface-variant); font-size:12px; }
  .rail-footnote { margin:12px 2px 0; color:var(--on-surface-variant); font-size:10px; line-height:1.4; }
  @media(max-width:850px) { .globe-layout { grid-template-columns:1fr; } .server-rail { max-height:340px; } .globe-canvas-wrap { height: min(60vw,480px); min-height:310px; } }
  @media(max-width:520px) { .globe-card,.server-rail { padding:12px; } .globe-heading { flex-direction:column; } .globe-canvas-wrap { min-height:280px; } .globe-hint { white-space:normal; } .map-attribution { flex-direction:column; text-align:left; } }
</style>
