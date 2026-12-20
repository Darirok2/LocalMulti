(() => {
  "use strict";

  // Demo showcase tabs on landing page
  const demoTabs = Array.from(document.querySelectorAll("[data-demo-tab]"));
  const demoPanels = Array.from(document.querySelectorAll("[data-demo-panel]"));
  for (const btn of demoTabs) {
    btn.addEventListener("click", () => {
      const target = btn.getAttribute("data-demo-tab");
      for (const b of demoTabs) b.classList.toggle("active", b === btn);
      for (const p of demoPanels) {
        p.classList.toggle("active", p.getAttribute("data-demo-panel") === target);
      }
    });
  }

  // Language switcher tabs in docs
  for (const group of document.querySelectorAll("[data-lang-group]")) {
    const tabs = Array.from(group.querySelectorAll("[data-lang-tab]"));
    const panels = Array.from(group.querySelectorAll("[data-lang-panel]"));
    for (const btn of tabs) {
      btn.addEventListener("click", () => {
        const target = btn.getAttribute("data-lang-tab");
        for (const b of tabs) b.classList.toggle("active", b === btn);
        for (const p of panels) {
          p.classList.toggle("active", p.getAttribute("data-lang-panel") === target);
        }
      });
    }
  }

  // Copy buttons for code blocks
  function copyTextFallback(text) {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.className = "sr-copy-buffer";
    document.body.appendChild(ta);
    ta.select();
    let ok = false;
    try {
      ok = document.execCommand("copy");
    } catch {}
    document.body.removeChild(ta);
    return ok;
  }

  for (const btn of document.querySelectorAll(".copy-btn")) {
    btn.addEventListener("click", async () => {
      const wrap = btn.closest(".code-wrap");
      const pre = wrap ? wrap.querySelector("pre") : null;
      if (!pre) return;
      const text = pre.textContent || "";
      let ok = false;
      try {
        if (window.isSecureContext && navigator.clipboard && navigator.clipboard.writeText) {
          await navigator.clipboard.writeText(text);
          ok = true;
        }
      } catch {}
      if (!ok) ok = copyTextFallback(text);
      const prev = btn.textContent;
      btn.textContent = ok ? "Скопировано" : "Не удалось";
      setTimeout(() => {
        btn.textContent = prev || "Копировать";
      }, 1600);
    });
  }

  // Active TOC highlight on scroll
  const tocLinks = Array.from(document.querySelectorAll(".sidebar-nav a[href^='#']"));
  if (tocLinks.length > 0 && "IntersectionObserver" in window) {
    const byId = new Map();
    for (const link of tocLinks) {
      const id = (link.getAttribute("href") || "").slice(1);
      if (id) byId.set(id, link);
    }
    const observer = new IntersectionObserver(
      (entries) => {
        for (const entry of entries) {
          if (entry.isIntersecting) {
            const link = byId.get(entry.target.id);
            if (link) {
              for (const l of tocLinks) l.classList.remove("active");
              link.classList.add("active");
            }
          }
        }
      },
      { rootMargin: "-15% 0px -70% 0px", threshold: 0.01 }
    );
    for (const id of byId.keys()) {
      const el = document.getElementById(id);
      if (el) observer.observe(el);
    }
  }
})();
