// The picture at the top: a table, the pages it is stored in, and the file, one
// above the other. A cut moves through them and opens each layer on the next.
// Plain WebGL, so that the page needs no library.

const VERTEX = `#version 300 es
in vec2 corner, arc; in float level, face;
in vec3 at, size; in vec4 look; // look: color, layer, radius, liveliness
uniform vec2 scale; uniform float time;
out vec3 world; out vec2 flat2; out float up, faceOf;
flat out vec2 halfSize; flat out vec3 kind; flat out float tall;
void main() {
  float h = size.y;
  if (look.w > 0.) h *= .55 + .45 * sin(time * 1.1 + at.x * .9 + at.z * 1.3 + look.w * 6.3);
  vec2 local = corner * (size.xz - look.z) + arc * look.z;
  world = vec3(at.x + local.x, at.y + level * h, at.z + local.y);
  flat2 = local; up = level; faceOf = face; halfSize = size.xz; tall = h;
  kind = look.xyz;
  // Seen from the corner, with every axis equally long.
  float x = (world.x - world.z) * .70711;
  float y = world.y * .81650 - (world.x + world.z) * .40825;
  float near = (world.x + world.z) * .57735 + world.y * .57735;
  gl_Position = vec4(x * scale.x, y * scale.y, -near * .05, 1.);
}`;

const FRAGMENT = `#version 300 es
precision highp float;
in vec3 world; in vec2 flat2; in float up, faceOf;
flat in vec2 halfSize; flat in vec3 kind; flat in float tall;
uniform vec3 colors[13]; uniform vec3 cuts;
out vec4 result;
float cutOf(float layer) { return layer < .5 ? cuts.x : layer < 1.5 ? cuts.y : cuts.z; }
void main() {
  float past = world.x - cutOf(kind.y);
  vec3 base = colors[int(kind.x)];
  vec2 q = abs(flat2) - halfSize + kind.z;
  float inside = -(length(max(q, 0.)) + min(max(q.x, q.y), 0.) - kind.z);
  float edge = faceOf > .5 ? min(up, 1. - up) * tall : inside;
  float line = 1. - smoothstep(.4, 1.4, edge / max(fwidth(edge), 1e-4));
  if (past > 0.) {
    // What was cut away stays as an outline that fades with the distance.
    float ghost = line * smoothstep(3.6, 0., past) * .55;
    if (ghost < .03 || !gl_FrontFacing) discard;
    result = vec4(colors[10] * ghost, ghost);
    return;
  }
  vec3 color;
  if (!gl_FrontFacing) {
    // Looking into the box: this is the face of the cut.
    color = colors[8];
  } else {
    vec3 normal = normalize(cross(dFdx(world), dFdy(world)));
    float light = abs(normal.y) > .5 ? 1. : mix(.80, .62, abs(normal.x));
    color = base * light;
    if (kind.y > .5) {
      // The layer above throws its shadow down.
      float above = cutOf(kind.y - 1.);
      color = mix(color, colors[12], .62 * smoothstep(above + .9, above - .7, world.x));
    }
  }
  color = mix(color, colors[9], smoothstep(-.16, -.02, past) * step(kind.y, 1.5));
  result = vec4(color, 1.);
}`;

const PLATE = 0, CELL = 1, HEADER = 2, CHOSEN = 3, PAGE = 4, RECORD = 5, BYTE = 6, BYTE_LIGHT = 7, BED = 11;
const rgb = (hex) => [1, 3, 5].map((at) => parseInt(hex.slice(at, at + 2), 16) / 255);
// In the order of the names above, with the cut, its edge and the outlines at 8 to 10,
// and the shadow at the end.
const THEMES = {
  light: ["#0f4c5c", "#5fa8b8", "#f4f1de", "#ffb703", "#c3dfe5", "#2f7f90", "#5fa8b8", "#f4f1de", "#17687c", "#ffffff", "#0f4c5c", "#0f4c5c", "#3c7988"],
  dark: ["#12596b", "#5fa8b8", "#f4f1de", "#ffb703", "#23788b", "#a5d8e2", "#2b7c8d", "#a5d8e2", "#0d4351", "#d6f8ff", "#7fd0e0", "#0e4452", "#07303b"],
};
for (const name in THEMES) THEMES[name] = THEMES[name].flatMap(rgb);

const WIDE = 10, DEEP = 9, STEP = 3.5, THICK = 0.85;
const TOPS = [STEP, 0, -STEP];

/** The boxes, from the lowest layer up, so outlines are drawn over what is below. */
function boxes() {
  const all = [];
  const add = (x, y, z, w, h, d, color, layer, radius = 0.12, lively = 0) =>
    all.push(x, y, z, w / 2, h, d / 2, color, layer, radius, lively);
  const noise = (a, b) => { const n = Math.sin(a * 127.1 + b * 311.7) * 43758.5453; return n - Math.floor(n); };

  // The file: a bed of bytes.
  add(0, TOPS[2] - THICK, 0, WIDE, THICK, DEEP, BED, 2, 0.4);
  for (let i = 0; i < 18; i++) for (let j = 0; j < 16; j++) {
    const x = -4.42 + i * 0.52, z = -3.9 + j * 0.52, n = noise(i, j);
    const chosen = j === 11 && i > 11 && i < 16;
    if (n < 0.1 && !chosen) continue;
    add(x, TOPS[2], z, 0.4, chosen ? 0.8 : 0.16 + n * 0.55, 0.4, chosen ? CHOSEN : n > 0.8 ? BYTE_LIGHT : BYTE, 2, 0.05, chosen ? 0 : n);
  }
  // The pages, each with some records.
  add(0, TOPS[1] - THICK, 0, WIDE, THICK, DEEP, BED, 1, 0.4);
  for (let i = 0; i < 4; i++) for (let j = 0; j < 3; j++) {
    const x = -3.75 + i * 2.5, z = -3 + j * 3;
    add(x, TOPS[1], z, 2.2, 0.14, 2.7, PAGE, 1, 0.2);
    for (let k = 0; k < 5; k++) {
      const chosen = i === 2 && j === 1 && k === 3;
      const w = chosen ? 1.8 : 0.9 + noise(i * 9 + k, j) * 0.95;
      if (k < 3 + noise(i, j * 7) * 3) add(x - 0.92 + w / 2, TOPS[1] + 0.14, z - 1.0 + k * 0.5, w, chosen ? 0.34 : 0.1, 0.3, chosen ? CHOSEN : RECORD, 1, 0.08);
    }
  }
  // The table: a header, then rows of cells with one selected, like the icon.
  add(0, TOPS[0] - THICK, 0, WIDE, THICK, DEEP, PLATE, 0, 0.4);
  const columns = [1.25, 3.5, 2.2, 1.45];
  for (let row = 0; row < 7; row++) {
    let x = -4.55;
    const z = -3.72 + row * 1.24;
    if (row === 0) { add(0, TOPS[0], z, 9.1, 0.3, 0.95, HEADER, 0, 0.24); continue; }
    columns.forEach((w, column) => {
      const chosen = row === 4 && column === 1;
      add(x + w / 2, TOPS[0], z, w, chosen ? 0.55 : 0.2, 0.95, chosen ? CHOSEN : CELL, 0, 0.22);
      x += w + 0.233;
    });
  }
  return new Float32Array(all);
}

/** A box with rounded corners: corner, arc, level and face of each vertex. */
function mesh() {
  const ring = [], points = [], index = [], STEPS = 5;
  [[1, 1], [-1, 1], [-1, -1], [1, -1]].forEach(([x, z], quarter) => {
    for (let i = 0; i <= STEPS; i++) {
      const angle = (quarter + i / STEPS) * Math.PI / 2;
      ring.push([x, z, Math.cos(angle), Math.sin(angle)]);
    }
  });
  const count = ring.length;
  for (const [level, face] of [[1, 0], [0, 0], [1, 1], [0, 1]]) for (const point of ring) points.push(...point, level, face);
  for (let i = 1; i < count - 1; i++) index.push(0, i + 1, i, count, count + i, count + i + 1);
  for (let i = 0; i < count; i++) {
    const a = 2 * count + i, b = 2 * count + (i + 1) % count;
    index.push(a, b, a + count, b, b + count, a + count);
  }
  return [new Float32Array(points), new Uint16Array(index)];
}

const smooth = (from, to, value) => { const t = Math.min(1, Math.max(0, (value - from) / (to - from))); return t * t * (3 - 2 * t); };
const LOOP = 14;
/** Where the first cut is: closed, open, held, and closed again. */
const cutAt = (time) => {
  const t = time % LOOP;
  return 5.4 - 7.4 * (smooth(0.6, 5, t) - smooth(9, 13.4, t));
};

export function start(figure, { still, isDark }) {
  const canvas = figure.querySelector("canvas");
  const gl = canvas.getContext("webgl2", { antialias: true, alpha: true, powerPreference: "low-power" });
  if (!gl) return null;

  const program = gl.createProgram();
  for (const [type, source] of [[gl.VERTEX_SHADER, VERTEX], [gl.FRAGMENT_SHADER, FRAGMENT]]) {
    const shader = gl.createShader(type);
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    gl.attachShader(program, shader);
  }
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) return null;
  gl.useProgram(program);

  const attribute = (data, names, stride, perBox) => {
    gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer());
    gl.bufferData(gl.ARRAY_BUFFER, data, gl.STATIC_DRAW);
    let offset = 0;
    for (const [name, size] of names) {
      const at = gl.getAttribLocation(program, name);
      gl.enableVertexAttribArray(at);
      gl.vertexAttribPointer(at, size, gl.FLOAT, false, stride * 4, offset * 4);
      gl.vertexAttribDivisor(at, perBox ? 1 : 0);
      offset += size;
    }
  };
  const [points, index] = mesh(), all = boxes();
  attribute(points, [["corner", 2], ["arc", 2], ["level", 1], ["face", 1]], 6, false);
  attribute(all, [["at", 3], ["size", 3], ["look", 4]], 10, true);
  gl.bindBuffer(gl.ELEMENT_ARRAY_BUFFER, gl.createBuffer());
  gl.bufferData(gl.ELEMENT_ARRAY_BUFFER, index, gl.STATIC_DRAW);
  gl.enable(gl.DEPTH_TEST);
  gl.depthFunc(gl.LEQUAL);
  gl.enable(gl.BLEND);
  gl.blendFunc(gl.ONE, gl.ONE_MINUS_SRC_ALPHA);
  const place = Object.fromEntries(["scale", "time", "colors", "cuts"].map((name) => [name, gl.getUniformLocation(program, name)]));

  // The part of the scene that has to fit, in its own units.
  const VIEW = 15;
  let time = still ? 7 : 0, last = 0, frame = 0, seen = true, paused = still;
  let follow = null, first = cutAt(time), second = first + 3;
  let theme = THEMES.light;

  function draw() {
    gl.viewport(0, 0, canvas.width, canvas.height);
    gl.clearColor(0, 0, 0, 0);
    gl.clear(gl.COLOR_BUFFER_BIT | gl.DEPTH_BUFFER_BIT);
    gl.uniform2f(place.scale, 2 / VIEW, 2 / VIEW * canvas.width / canvas.height);
    gl.uniform1f(place.time, time);
    gl.uniform3fv(place.colors, theme);
    gl.uniform3f(place.cuts, first, second, 99);
    gl.drawElementsInstanced(gl.TRIANGLES, index.length, gl.UNSIGNED_SHORT, 0, all.length / 10);
  }

  function step(now) {
    frame = 0;
    const passed = Math.min(0.05, (now - last) / 1000);
    last = now;
    time += passed;
    const goal = follow ?? cutAt(time);
    // The second cut trails the first, so the layers open one after the other.
    first += (goal - first) * Math.min(1, passed * 7);
    second += (Math.min(5.4, first + 3.1) - second) * Math.min(1, passed * 3);
    draw();
    run();
  }

  function run() {
    if (!frame && seen && !paused && !document.hidden) frame = requestAnimationFrame(step);
  }

  function resize() {
    const ratio = Math.min(devicePixelRatio || 1, 2);
    const size = Math.round(canvas.clientWidth * ratio);
    if (!size) return;
    canvas.width = size;
    canvas.height = Math.round(canvas.clientHeight * ratio);
    draw();
  }

  const recolor = () => {
    theme = isDark() ? THEMES.dark : THEMES.light;
    draw();
  };

  if (still) second = Math.min(5.4, first + 3.1);
  recolor();
  new ResizeObserver(resize).observe(canvas);
  new IntersectionObserver(([entry]) => { seen = entry.isIntersecting; last = performance.now(); run(); }).observe(canvas);
  document.addEventListener("visibilitychange", () => { last = performance.now(); run(); });
  // A mouse moves the cut itself.
  canvas.addEventListener("pointermove", (event) => {
    if (event.pointerType !== "mouse") return;
    const box = canvas.getBoundingClientRect();
    follow = -4.6 + 10 * (event.clientX - box.left) / box.width;
  });
  canvas.addEventListener("pointerleave", () => { follow = null; });
  figure.classList.add("ready");
  return {
    recolor,
    pause(value) { paused = value; last = performance.now(); run(); },
    /** Shows one moment. The preview picture for links is made with this. */
    show(moment) { paused = true; time = moment; first = cutAt(moment); second = Math.min(5.4, first + 3.1); draw(); },
  };
}
