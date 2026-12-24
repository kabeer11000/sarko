// Phones and tablets cannot run Sarko: instead of offering a download, ask the visitor
// to open the download page on their computer and help them send the link there.
(function () {
  var ua = navigator.userAgent;
  var mobile = /Android|iPhone|iPad|iPod/i.test(ua) ||
    (navigator.platform === "MacIntel" && navigator.maxTouchPoints > 1) ||
    (navigator.userAgentData && navigator.userAgentData.mobile);
  if (!mobile) return;
  document.documentElement.classList.add("mobile");

  var url = "https://sarko.kabeers.network/download/";
  var dialog;

  function build() {
    dialog = document.createElement("dialog");
    dialog.className = "send-to-pc";
    dialog.innerHTML =
      '<h2>Sarko runs on Windows</h2>' +
      '<p>There is no version for phones or tablets. Open this page on your computer to download it:</p>' +
      '<p class="send-url">' + url.replace("https://", "") + '</p>' +
      '<div class="send-actions">' +
      (navigator.share ? '<button type="button" class="button primary" data-act="share">Share link</button>' : '') +
      '<button type="button" class="button" data-act="copy">Copy link</button>' +
      '<a class="button" href="mailto:?subject=' + encodeURIComponent("Download Sarko") +
      '&body=' + encodeURIComponent(url) + '">Email link</a>' +
      '<button type="button" class="button" data-act="close">Close</button>' +
      '</div>';
    dialog.addEventListener("click", function (e) {
      if (e.target === dialog) return dialog.close();
      var act = e.target.getAttribute && e.target.getAttribute("data-act");
      if (act === "close") dialog.close();
      if (act === "share") navigator.share({ title: "Download Sarko", url: url }).catch(function () {});
      if (act === "copy") {
        var btn = e.target;
        (navigator.clipboard ? navigator.clipboard.writeText(url) : Promise.reject())
          .then(function () { btn.textContent = "Copied"; }, function () { btn.textContent = "Copy failed"; });
      }
    });
    document.body.appendChild(dialog);
  }

  document.addEventListener("click", function (e) {
    var a = e.target.closest && e.target.closest("a[href]");
    if (!a) return;
    var href = a.getAttribute("href");
    // The header button and release links are download actions; the Download page itself stays readable.
    if (a.closest("header") && href === "/download/" || href.indexOf("/sarko/releases") !== -1) {
      e.preventDefault();
      if (!dialog) build();
      dialog.showModal();
    }
  });
})();
