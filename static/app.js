(function () {
  "use strict";

  // 1. Auto-detect guest timezone on first visit when ?tz= is not specified
  var tzSelect = document.getElementById("guest-tz-select");
  if (tzSelect) {
    var params = new URLSearchParams(window.location.search);
    if (!params.has("tz")) {
      try {
        var detected = Intl.DateTimeFormat().resolvedOptions().timeZone;
        if (detected) {
          var hasOpt = Array.from(tzSelect.options).some(function (o) {
            return o.value === detected;
          });
          if (!hasOpt) {
            var opt = document.createElement("option");
            opt.value = detected;
            opt.textContent = detected;
            tzSelect.appendChild(opt);
          }
          tzSelect.value = detected;
          params.set("tz", detected);
          window.location.replace(window.location.pathname + "?" + params.toString());
          return;
        }
      } catch (_) {}
    }

    tzSelect.addEventListener("change", function () {
      var next = new URLSearchParams(window.location.search);
      next.set("tz", tzSelect.value);
      window.location.href = window.location.pathname + "?" + next.toString();
    });
  }

  // 2. Progressive-enhancement slot pill selector
  var slotInput = document.getElementById("selected-slot-input");
  var tzCompare = document.getElementById("tz-compare-text");
  var hostName = tzCompare ? tzCompare.getAttribute("data-host") || "host" : "host";
  document.querySelectorAll("[data-slot-rfc]").forEach(function (btn) {
    btn.addEventListener("click", function () {
      document.querySelectorAll("[data-slot-rfc]").forEach(function (b) {
        b.classList.remove("selected");
      });
      btn.classList.add("selected");
      if (slotInput) {
        slotInput.value = btn.getAttribute("data-slot-rfc") || "";
      }
      if (tzCompare) {
        var g = btn.getAttribute("data-guest-time") || "";
        var h = btn.getAttribute("data-host-time") || "";
        tzCompare.textContent = g + " your time = " + h + " " + hostName + "'s time";
      }
    });
  });

  // 3. One-click copy buttons
  document.querySelectorAll("[data-copy]").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var text = btn.getAttribute("data-copy") || "";
      if (!text) return;
      var orig = btn.textContent;
      var done = function () {
        btn.textContent = "Copied";
        setTimeout(function () {
          btn.textContent = orig;
        }, 1500);
      };
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(done).catch(done);
      } else {
        done();
      }
    });
  });

  // 4. MCP config snippet tabs
  var codeTabs = document.querySelectorAll("[data-mcp-tab]");
  var copySnippetBtn = document.getElementById("copy-mcp-snippet-btn");
  codeTabs.forEach(function (tab) {
    tab.addEventListener("click", function () {
      var targetId = tab.getAttribute("data-mcp-tab");
      codeTabs.forEach(function (t) {
        t.classList.remove("active");
      });
      tab.classList.add("active");
      document.querySelectorAll("[data-mcp-panel]").forEach(function (panel) {
        var active = panel.getAttribute("data-mcp-panel") === targetId;
        panel.style.display = active ? "block" : "none";
        if (active && copySnippetBtn) {
          copySnippetBtn.setAttribute("data-copy", panel.textContent || "");
        }
      });
    });
  });

  // 5. Meeting Type duration quick-select pills
  document.querySelectorAll("[data-duration-pill]").forEach(function (btn) {
    btn.addEventListener("click", function () {
      var val = btn.getAttribute("data-duration-pill");
      var form = btn.closest("form");
      if (!form || !val) return;
      var input = form.querySelector('input[name="duration_minutes"]');
      if (input) input.value = val;
      form.querySelectorAll("[data-duration-pill]").forEach(function (p) {
        p.classList.toggle("active", p === btn);
      });
    });
  });

  // 6. Calendar Quick Connect / Google OAuth tab toggle & Personal Video Room reveal
  document.querySelectorAll("[data-cal-tab]").forEach(function (tab) {
    tab.addEventListener("click", function (e) {
      e.preventDefault();
      var target = tab.getAttribute("data-cal-tab");
      document.querySelectorAll("[data-cal-tab]").forEach(function (t) {
        t.classList.toggle("active", t === tab);
      });
      document.querySelectorAll("[data-cal-panel]").forEach(function (panel) {
        panel.style.display =
          panel.getAttribute("data-cal-panel") === target ? "block" : "none";
      });
      if (window.history && window.history.replaceState) {
        window.history.replaceState(null, "", "/admin/calendars?tab=" + target);
      }
    });
  });

  var personalLinkWrap = document.getElementById("personal-link-wrap");
  var videoModeInput = document.getElementById("video-mode-input");
  document.querySelectorAll("[data-video-mode]").forEach(function (pill) {
    pill.addEventListener("click", function () {
      var mode = pill.getAttribute("data-video-mode") || "jitsi";
      document.querySelectorAll("[data-video-mode]").forEach(function (p) {
        p.classList.toggle("active", p === pill);
      });
      if (videoModeInput) videoModeInput.value = mode;
      if (personalLinkWrap) {
        personalLinkWrap.style.display = mode === "static" ? "flex" : "none";
      }
      if (mode === "jitsi") {
        var form = pill.closest("form");
        if (form) form.submit();
      }
    });
  });
})();
