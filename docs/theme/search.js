// Search in the top bar: mdBook's icon-only toggle gets a label and its key, so it reads as a search box.
(() => {
    const toggle = document.getElementById("mdbook-search-toggle");
    const buttons = document.querySelector(".right-buttons");
    if (!toggle || !buttons) return;
    toggle.classList.add("rooz-search");
    const label = document.createElement("span");
    label.className = "rooz-search-label";
    label.textContent = "Search";
    const key = document.createElement("kbd");
    key.textContent = "/";
    toggle.append(label, key);
    buttons.prepend(toggle);
})();
