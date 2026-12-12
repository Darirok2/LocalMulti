(() => {
  "use strict";

  const { invoke } = window.__TAURI__.core;
  const { listen } = window.__TAURI__.event;

  let currentStep = 1;
  let installedExecutable = "";
  let isInstalling = false;

  const el = {
    titlebar: document.getElementById("titlebar"),
    minBtn: document.getElementById("minBtn"),
    closeBtn: document.getElementById("closeBtn"),
    versionTag: document.getElementById("versionTag"),
    errorBox: document.getElementById("errorBox"),

    stepPages: [
      document.getElementById("step1"),
      document.getElementById("step2"),
      document.getElementById("step3"),
      document.getElementById("step4"),
    ],
    stepDots: Array.from(document.querySelectorAll("[data-step-dot]")),

    quickInstallBtn: document.getElementById("quickInstallBtn"),
    customSetupBtn: document.getElementById("customSetupBtn"),
    installDirInput: document.getElementById("installDirInput"),
    browseDirBtn: document.getElementById("browseDirBtn"),
    chkDesktop: document.getElementById("chkDesktop"),
    chkStartMenu: document.getElementById("chkStartMenu"),
    chkRegister: document.getElementById("chkRegister"),
    backToStep1Btn: document.getElementById("backToStep1Btn"),
    startInstallBtn: document.getElementById("startInstallBtn"),

    installDetailText: document.getElementById("installDetailText"),
    progressPercentText: document.getElementById("progressPercentText"),
    progressFill: document.getElementById("progressFill"),
    tasks: [
      document.getElementById("taskItem1"),
      document.getElementById("taskItem2"),
      document.getElementById("taskItem3"),
      document.getElementById("taskItem4"),
    ],

    finishedPathText: document.getElementById("finishedPathText"),
    finishCloseBtn: document.getElementById("finishCloseBtn"),
    launchAppBtn: document.getElementById("launchAppBtn"),
  };

  function showError(msg) {
    if (!msg) {
      el.errorBox.classList.add("hidden");
      el.errorBox.textContent = "";
      return;
    }
    el.errorBox.textContent = msg;
    el.errorBox.classList.remove("hidden");
  }

  function goToStep(stepNum) {
    currentStep = stepNum;
    el.stepPages.forEach((page, idx) => {
      page.classList.toggle("active", idx + 1 === stepNum);
    });
    el.stepDots.forEach((dot) => {
      const n = Number.parseInt(dot.getAttribute("data-step-dot"), 10);
      dot.classList.toggle("active", n === stepNum && stepNum < 4);
      dot.classList.toggle("done", n < stepNum || stepNum === 4);
    });
  }

  function updateProgressUI(stepIdx, percent, detail) {
    el.progressFill.style.width = `${percent}%`;
    el.progressPercentText.textContent = `${percent}%`;
    if (detail) {
      el.installDetailText.textContent = detail;
    }
    el.tasks.forEach((item, idx) => {
      const num = idx + 1;
      item.classList.toggle("done", num < stepIdx || percent >= 100);
      item.classList.toggle("active", num === stepIdx && percent < 100);
    });
  }

  async function runInstallation() {
    if (isInstalling) return;
    isInstalling = true;
    el.closeBtn.disabled = true;
    el.quickInstallBtn.disabled = true;
    el.customSetupBtn.disabled = true;
    el.startInstallBtn.disabled = true;
    showError("");
    goToStep(3);
    updateProgressUI(1, 5, "Инициализация установщика…");

    const options = {
      installDir: el.installDirInput.value.trim(),
      createDesktopShortcut: el.chkDesktop.checked,
      createStartMenuShortcut: el.chkStartMenu.checked,
      registerUninstaller: el.chkRegister.checked,
    };

    try {
      const result = await invoke("start_install", { options });
      installedExecutable = result.executablePath;
      el.finishedPathText.textContent = `Установлено в: ${result.installDir}`;
      updateProgressUI(4, 100, "Установка успешно завершена!");

      setTimeout(() => {
        goToStep(4);
      }, 420);
    } catch (err) {
      showError(String(err));
      goToStep(2);
    } finally {
      isInstalling = false;
      el.closeBtn.disabled = false;
      el.quickInstallBtn.disabled = false;
      el.customSetupBtn.disabled = false;
      el.startInstallBtn.disabled = false;
    }
  }

  async function init() {
    el.quickInstallBtn.disabled = true;
    el.customSetupBtn.disabled = true;
    el.startInstallBtn.disabled = true;

    el.titlebar.addEventListener("mousedown", (e) => {
      if (e.target.closest(".window-controls")) return;
      if (e.buttons === 1) {
        invoke("window_start_drag").catch(() => {});
      }
    });

    el.minBtn.addEventListener("click", () => invoke("window_minimize"));
    el.closeBtn.addEventListener("click", () => {
      if (isInstalling) return;
      invoke("window_close");
    });

    el.customSetupBtn.addEventListener("click", () => {
      showError("");
      goToStep(2);
    });

    el.backToStep1Btn.addEventListener("click", () => {
      showError("");
      goToStep(1);
    });

    el.quickInstallBtn.addEventListener("click", () => {
      runInstallation();
    });

    el.startInstallBtn.addEventListener("click", () => {
      runInstallation();
    });

    el.browseDirBtn.addEventListener("click", async () => {
      if (el.browseDirBtn.disabled || isInstalling) return;
      el.browseDirBtn.disabled = true;
      try {
        const picked = await invoke("pick_install_dir", {
          currentDir: el.installDirInput.value.trim(),
        });
        if (picked) {
          el.installDirInput.value = picked;
        }
      } catch (err) {
        showError(`Ошибка выбора папки: ${err}`);
      } finally {
        el.browseDirBtn.disabled = false;
      }
    });

    el.launchAppBtn.addEventListener("click", async () => {
      if (!installedExecutable || el.launchAppBtn.disabled) return;
      el.launchAppBtn.disabled = true;
      try {
        await invoke("launch_installed_app", { executablePath: installedExecutable });
        await invoke("window_close");
      } catch (err) {
        el.launchAppBtn.disabled = false;
        showError(String(err));
      }
    });

    el.finishCloseBtn.addEventListener("click", () => invoke("window_close"));

    await listen("install-progress", (event) => {
      const p = event.payload;
      if (p) {
        updateProgressUI(p.step, p.percent, p.detail);
      }
    });

    try {
      const info = await invoke("get_installer_info");
      el.versionTag.textContent = `v${info.version}`;
      el.installDirInput.value = info.defaultInstallDir;
      el.quickInstallBtn.disabled = false;
      el.customSetupBtn.disabled = false;
      el.startInstallBtn.disabled = false;
    } catch (err) {
      showError(`Ошибка инициализации: ${err}`);
    }
  }

  window.addEventListener("DOMContentLoaded", init);
})();
