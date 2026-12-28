{
  const root = document.documentElement;
  const find = (selector) => document.querySelector(selector);
  const darkSystem = matchMedia("(prefers-color-scheme: dark)");
  const calm = matchMedia("(prefers-reduced-motion: reduce)");
  let scene = null;

  // Theme
  const isDark = () => (root.dataset.theme ? root.dataset.theme === "dark" : darkSystem.matches);
  const themeColors = document.querySelectorAll('meta[name="theme-color"]');
  const colorBrowser = () => {
    const [light, dark] = ["#e4eff1", "#062129"];
    themeColors[0].content = root.dataset.theme ? (isDark() ? dark : light) : light;
    themeColors[1].content = root.dataset.theme ? (isDark() ? dark : light) : dark;
  };
  const refresh = () => { colorBrowser(); scene?.recolor(); };
  const saved = root.dataset.theme;
  if (saved) { find(`.themes [value="${saved}"]`).checked = true; colorBrowser(); }
  find(".themes").addEventListener("change", ({ target }) => {
    const before = isDark();
    const apply = () => {
      if (target.value) root.dataset.theme = target.value; else delete root.dataset.theme;
      refresh();
    };
    try { target.value ? localStorage.setItem("theme", target.value) : localStorage.removeItem("theme"); } catch {}
    const after = target.value ? target.value === "dark" : darkSystem.matches;
    if (before === after || calm.matches || !document.startViewTransition) return apply();
    root.classList.add("switching");
    document.startViewTransition(apply).finished.finally(() => root.classList.remove("switching"));
  });
  darkSystem.addEventListener("change", refresh);

  // The computer in front of the visitor. Phones cannot run Litable.
  const agent = navigator.userAgent;
  const system = /Android|iPhone|iPad|Mobile/.test(agent) ? null
    : /Windows/.test(agent) ? "Windows" : /Mac/.test(agent) ? "macOS" : /Linux|X11/.test(agent) ? "Linux" : null;
  if (system) {
    find("#system").textContent = ` for ${system}`;
    find(`.packages [data-system="${system}"]`).classList.add("yours");
  }

  // Light and dark side by side
  const compare = find(".compare");
  compare.querySelector("input").addEventListener("input", ({ target }) => compare.style.setProperty("--at", target.value));

  // The edit that shows its SQL
  const demo = find("#demo"), code = demo.querySelector("code"), [save, cancel] = demo.querySelectorAll("button");
  const fields = [...demo.querySelectorAll("input")];
  const say = (text, ready) => { code.textContent = text; save.disabled = cancel.disabled = !ready; };
  const changed = () => fields.filter((field) => field.value.trim() !== field.defaultValue);
  demo.addEventListener("input", ({ target }) => {
    // One cell at a time, as in the app.
    for (const field of fields) if (field !== target) field.value = field.defaultValue;
    for (const field of fields) field.classList.toggle("changed", changed().includes(field));
    if (!changed().length) return say("Nothing to save yet.", false);
    const text = target.value.trim();
    const value = /^-?\d+(\.\d+)?$/.test(text) ? text : `'${text.replaceAll("'", "''")}'`;
    say(`UPDATE "products" SET "${target.name}" = ${value} WHERE "id" = ${target.closest("tr").dataset.id};`, true);
  });
  const settle = (text) => { for (const field of fields) field.classList.remove("changed"); say(text, false); };
  demo.addEventListener("submit", (event) => {
    event.preventDefault();
    if (!changed().length) return;
    for (const field of fields) field.defaultValue = field.value = field.value.trim();
    settle("Saved. 1 row changed, here on this page only.");
  });
  demo.addEventListener("reset", () => settle("Nothing to save yet."));

  // The picture comes last, so it never delays the text.
  const figure = find("#scene"), pause = find(".pause");
  const fallback = () => {
    const image = Object.assign(new Image(640, 640), { src: "img/scene.webp", alt: "" });
    figure.append(image);
  };
  const open = async () => {
    try {
      const { start } = await import("./scene.js");
      scene = start(figure, { still: calm.matches, isDark });
      if (!scene) return fallback();
      figure.scene = scene;
    } catch { return fallback(); }
    if (calm.matches) return;
    pause.hidden = false;
    let paused = false;
    pause.addEventListener("click", () => {
      paused = !paused;
      pause.textContent = paused ? "Play" : "Pause";
      scene.pause(paused);
    });
  };
  const later = window.requestIdleCallback ?? ((run) => setTimeout(run, 200));
  if (document.readyState === "complete") later(open); else addEventListener("load", () => later(open));
}
