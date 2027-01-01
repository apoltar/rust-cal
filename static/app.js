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
})();
