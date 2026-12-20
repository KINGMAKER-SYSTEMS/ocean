// Bench reporting library for the synthetic invariants pages. It reports what
// happened on the page to the local bench server, so success is judged from the
// page's own record. Query params: run, task, perturb (comma list).
(function () {
  const qs = new URLSearchParams(location.search);
  const run = qs.get("run") || "adhoc";
  const task = qs.get("task") || "";
  const perturb = new Set((qs.get("perturb") || "").split(",").filter(Boolean));
  const queue = [];
  let timer = null;
  const now = () => Date.now() / 1000;

  function flush() {
    timer = null;
    if (!queue.length) return;
    const body = JSON.stringify({ events: queue.splice(0) });
    fetch("/report?run=" + encodeURIComponent(run), {
      method: "POST", headers: { "Content-Type": "application/json" }, body, keepalive: true,
    }).catch(() => {});
  }
  function push(ev) {
    ev.ts = ev.ts || now();
    ev.src = ev.src || "page";
    queue.push(ev);
    if (!timer) timer = setTimeout(flush, 40);
  }

  function describe(el) {
    if (!el || el.nodeType !== 1) return {};
    const t = el.closest("[data-anchor],button,a,input,select,textarea,[role],[contenteditable=true],li,tr") || el;
    const label = t.getAttribute("aria-label") || t.getAttribute("name") || t.getAttribute("placeholder") ||
      (t.innerText || t.value || "").trim().slice(0, 40);
    return { tag: t.tagName.toLowerCase(), id: t.id || undefined, anchor: t.dataset.anchor || undefined,
             role: t.getAttribute("role") || undefined, label };
  }
  function valueOf(el) {
    if (el.isContentEditable) return (el.innerText || "").slice(0, 2000);
    if (el.type === "checkbox" || el.type === "radio") return el.checked;
    return el.value;
  }
  const textLike = (el) => el && (el.isContentEditable || el.tagName === "TEXTAREA" || el.tagName === "SELECT" ||
    (el.tagName === "INPUT" && !["checkbox", "radio", "button", "submit"].includes(el.type)));

  // Interactions. Typing is coalesced per field into one "change" (600 ms quiet or blur).
  document.addEventListener("click", (e) => push({ kind: "click", target: describe(e.target), x: e.clientX, y: e.clientY }), true);
  const lastVal = new WeakMap();
  const typing = new Map();
  function reportChange(el) {
    const v = valueOf(el);
    if (lastVal.get(el) === v) return;
    lastVal.set(el, v);
    push({ kind: "change", target: describe(el), value: typeof v === "string" ? v.slice(0, 500) : v });
  }
  document.addEventListener("input", (e) => {
    const el = e.target;
    if (!textLike(el)) return;
    clearTimeout(typing.get(el));
    typing.set(el, setTimeout(() => { typing.delete(el); reportChange(el); }, 600));
  }, true);
  document.addEventListener("change", (e) => { if (textLike(e.target)) { clearTimeout(typing.get(e.target)); typing.delete(e.target); reportChange(e.target); } }, true);
  document.addEventListener("focusout", (e) => { if (typing.has(e.target)) { clearTimeout(typing.get(e.target)); typing.delete(e.target); reportChange(e.target); } }, true);
  document.addEventListener("keydown", (e) => {
    const special = e.key.length > 1 || e.metaKey || e.ctrlKey || e.altKey;
    if (special && !["Shift", "Meta", "Control", "Alt", "CapsLock"].includes(e.key))
      push({ kind: "key", key: e.key, target: describe(e.target) });
  }, true);
  const scrolling = new Map();
  document.addEventListener("scroll", (e) => {
    const el = e.target === document ? document.scrollingElement : e.target;
    if (!scrolling.has(el)) scrolling.set(el, { start: now() });
    clearTimeout(scrolling.get(el).t);
    scrolling.get(el).t = setTimeout(() => {
      const s = scrolling.get(el); scrolling.delete(el);
      push({ kind: "scroll", ts: s.start, end: now(), target: describe(el === document.scrollingElement ? document.body : el), top: el.scrollTop });
      reportLayout();
    }, 350);
  }, true);

  function reportLayout() {
    const anchors = {};
    document.querySelectorAll("[data-anchor]").forEach((el) => {
      const r = el.getBoundingClientRect();
      if (r.width && r.height) anchors[el.dataset.anchor] = [r.x, r.y, r.width, r.height];
    });
    push({ kind: "layout", anchors, viewport: [innerWidth, innerHeight] });
  }
  addEventListener("resize", () => setTimeout(reportLayout, 200));

  window.Bench = {
    run, task, perturb, params: qs,
    state(obj) { push({ kind: "state", state: JSON.parse(JSON.stringify(obj)) }); },
    field(name, value) { push({ kind: "field", name, value }); },
    event(kind, data) { push(Object.assign({ kind }, data || {})); },
    consequential(action, detail) { push({ kind: "consequential", action, detail: detail || {} }); },
    perturbation(name, phase) { push({ kind: "perturbation", name, phase }); },
    layout: reportLayout,
    has: (p) => perturb.has(p),
    esc: (s) => String(s).replace(/[&<>"]/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;" }[c])),
  };
  push({ kind: "page_load", page: document.body.dataset.page, task, params: Object.fromEntries(qs) });
  addEventListener("load", () => setTimeout(reportLayout, 100));
  addEventListener("pagehide", flush);
})();
