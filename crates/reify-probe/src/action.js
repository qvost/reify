({ term, goal }) => {
    const forbidden = /password|email|tel|phone|address|account|user|customer|token|secret|payment|card|delete|checkout/i;
    const destructive = /(?:^|[^a-z0-9])(delete|remove|create|update|send|checkout|pay|buy|logout|signout|purchase|reset|destroy|unsubscribe|log\s*out|sign\s*out)(?:$|[^a-z0-9])/i;
    const unsafeText = text => {
        try { text = decodeURIComponent(text); } catch { return true; }
        if (/%[0-9a-f]{2}/i.test(text)) return true;
        return destructive.test(text.replace(/([a-z])([A-Z])/g, "$1 $2"));
    };
    const discovery = /search|query|find|filter|(?:^|\W)q(?:$|\W)/i;
    const publicChoice = /(?:^|\W)(category|categories|type|sort|order|status|tag|tags|language|region|format|level|period|filter)(?:$|\W)/i;
    const metadata = (element) => [
        ...["type", "name", "id", "placeholder", "aria-label", "autocomplete",
            "title", "action", "formaction", "href", "data-tab", "aria-controls"].map(name => element.getAttribute(name) || ""),
        ...Array.from(element.labels || [], label => label.textContent || ""),
        element.matches("button, a, [role], [data-tab], input[type=submit], input[type=button]")
            ? (element.textContent || "") + " " + (element.value || "") : ""
    ].join(" ");
    const visible = element => element.isConnected && !element.matches(":disabled") && !element.readOnly &&
        !element.closest("[hidden], [inert], [aria-hidden=true], [aria-disabled=true]") &&
        getComputedStyle(element).visibility !== "hidden" && element.getClientRects().length > 0;
    const formOf = element => element.form || element.closest("form");
    // Named controls can shadow native form properties such as action/method.
    const formProperty = (form, name) => Object.getOwnPropertyDescriptor(HTMLFormElement.prototype, name).get.call(form);
    const safeUrl = href => {
        try {
            const url = new URL(href, location.href);
            return ["http:", "https:"].includes(url.protocol) && url.origin === location.origin &&
                !url.username && !url.password && !unsafeText(url.pathname + " " + url.search);
        } catch { return false; }
    };
    const safe = element => {
        if (!visible(element) || forbidden.test(metadata(element)) || unsafeText(metadata(element))) return false;
        if (element.type === "reset" || element.hasAttribute("download")) return false;
        if (element.hasAttribute("href") && (!safeUrl(element.getAttribute("href")) ||
            (element.target && element.target !== "_self"))) return false;
        if (element.hasAttribute("formmethod") && element.formMethod.toLowerCase() !== "get") return false;
        if (element.hasAttribute("formtarget") && element.formTarget !== "_self") return false;
        const form = formOf(element);
        if (!form) return !/(?:^|\W)submit(?:$|\W)/i.test(metadata(element));
        if (forbidden.test(metadata(form) + " " + form.textContent) ||
            unsafeText(metadata(form) + " " + form.textContent)) return false;
        if (Array.from(formProperty(form, "elements")).some(control => forbidden.test(metadata(control)) || unsafeText(metadata(control)))) return false;
        if (element.hasAttribute("formaction") && !safeUrl(element.formAction)) return false;
        const destination = new URL(formProperty(form, "action"), location.href);
        return ["http:", "https:"].includes(destination.protocol) &&
            !destination.username && !destination.password && !unsafeText(destination.href) &&
            formProperty(form, "method").toLowerCase() === "get" &&
            (!formProperty(form, "target") || formProperty(form, "target") === "_self");
    };
    const controls = Array.from(document.querySelectorAll(
        'button, a[href], input[type=button], input[type=submit], [role=tab], [role=button], [data-tab], [aria-controls]'
    )).slice(0, 512);
    const tab = element => {
        const panel = document.getElementById(element.getAttribute("aria-controls") || "");
        return element.getAttribute("role") === "tab" || element.hasAttribute("data-tab") ||
            (panel && element.matches('button, a, [role=button]'));
    };
    const inactive = element => element.getAttribute("aria-selected") !== "true" &&
        element.getAttribute("data-state") !== "active" &&
        !element.classList.contains("active") && !element.classList.contains("is-active");
    const label = element => [element.textContent || "", element.getAttribute("aria-label") || "",
        element.getAttribute("title") || "", element.getAttribute("value") || ""].join(" ").trim();
    const pagination = element => {
        if (tab(element) || element.hasAttribute("aria-current")) return false;
        const text = (element.getAttribute("aria-label") || element.textContent ||
            element.getAttribute("title") || element.getAttribute("value") || "").trim();
        const context = element.closest('nav, [role=navigation], [class*=pagination], [class*=pager], [id*=pagination]');
        const pageContext = context && /paginat|pager|pages/i.test([
            context.id, context.className, context.getAttribute("aria-label") || ""
        ].join(" "));
        return /^(?:load|show)\s+more(?:\s+\w+){0,3}$/i.test(text) ||
            /^next\s+(?:page|results)(?:\s+\d+)?$/i.test(text) ||
            /^(?:older|more)\s+(?:posts|results|items|stories)$/i.test(text) ||
            element.rel?.split(/\s+/).includes("next") ||
            (pageContext && /^(?:next|next page|page\s+\d+|\d+)$/i.test(text));
    };
    const keywords = (goal || "").toLowerCase().split(/[^\p{L}\p{N}]+/u)
        .filter(word => word.length > 2 && !["the", "for", "and", "with", "please", "show", "get", "tab", "tabs"].includes(word));
    const matches = element => keywords.some(word => label(element).toLowerCase()
        .split(/[^\p{L}\p{N}]+/u).includes(word));
    const activate = (elements, predicate) => {
        const page = location.origin + location.pathname + location.search;
        const pending = elements.map(element => ({element, form: formOf(element),
            action: formOf(element) ? formProperty(formOf(element), "action") : null, href: element.getAttribute("href")}));
        const next = () => {
            if (location.origin + location.pathname + location.search !== page) return;
            const item = pending.shift();
            if (!item) return;
            const {element, form, action, href} = item;
            if (safe(element) && predicate(element) && formOf(element) === form &&
                (form ? formProperty(form, "action") : null) === action && element.getAttribute("href") === href) element.click();
            // Dispatch the bounded queue within the caller's 200ms quiet window,
            // including when earlier tabs only reveal local content.
            if (pending.length) setTimeout(next, 50);
        };
        setTimeout(next, 0);
        return { acted: true };
    };
    const tabs = controls.filter(element => tab(element) && inactive(element) && safe(element));
    const pages = controls.filter(element => pagination(element) && safe(element));
    const matchedTabs = tabs.filter(matches);
    if (matchedTabs.length) return activate(matchedTabs.slice(0, 3), element => tab(element) && inactive(element));
    if (/\b(?:load|more|next|paginat\w*)\b/i.test(goal || "") && pages.length)
        return activate([pages.find(matches) || pages[0]], pagination);
    const formShape = form => {
        if (!form) return null;
        const controls = Array.from(formProperty(form, "elements")).filter(control =>
            control.name && visible(control) && !forbidden.test(metadata(control))
        ).map(control => {
            if (control.tagName === "INPUT" && ["search", "text"].includes(control.type)) {
                return {
                    name: control.name, kind: "string", required: control.required,
                    minLength: control.minLength >= 0 ? control.minLength : null,
                    maxLength: control.maxLength >= 0 ? control.maxLength : null
                };
            }
            if (control.tagName === "SELECT" && control.type === "select-one") {
                if (!publicChoice.test(metadata(control))) return null;
                const values = Array.from(control.options)
                    .filter(option => !option.disabled && !option.closest("optgroup[disabled]"))
                    .map(option => option.value);
                if (values.length > 64 || values.some(value =>
                    value.length > 64 || (value !== "" && !/^[A-Za-z0-9][A-Za-z0-9_.:-]*$/.test(value)))) return null;
                return { name: control.name, kind: "enum", required: control.required, values };
            }
            return null;
        }).filter(Boolean);
        if (controls.length === 0 || controls.length > 64 ||
            new Set(controls.map(control => control.name)).size !== controls.length) return null;
        return { destination: formProperty(form, "action"), method: formProperty(form, "method").toUpperCase(), controls };
    };
    const inputs = Array.from(document.querySelectorAll("input"));
    const input = inputs.find(element =>
        (element.type === "search" || (element.type === "text" && discovery.test(metadata(element)))) &&
        safe(element));
    if (input) {
        const form = input.form;
        const destination = form ? formProperty(form, "action") : null;
        const stillSafe = () => input.form === form && safe(input) &&
            (!form || formProperty(form, "action") === destination);
        const result = { acted: true, destination, form: formShape(form) };
        input.focus();
        if (!stillSafe()) return result;
        // Use the native setter so controlled inputs observe the subsequent event.
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(input, term);
        input.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
        if (!stillSafe()) return result;
        input.dispatchEvent(new Event("change", { bubbles: true, composed: true }));
        if (stillSafe()) {
            const options = { key: "Enter", code: "Enter", keyCode: 13, which: 13, bubbles: true, cancelable: true };
            const enter = input.dispatchEvent(new KeyboardEvent("keydown", options));
            if (stillSafe()) input.dispatchEvent(new KeyboardEvent("keyup", options));
            // Synthetic Enter has no browser default action. Submit only a checked
            // GET search form, after returning the destination to the capture loop.
            if (enter && form && stillSafe()) {
                setTimeout(() => {
                    if (stillSafe()) HTMLFormElement.prototype.requestSubmit.call(form);
                }, 0);
            }
        }
        return result;
    }
    const button = controls
        .find(element => ["button", "submit"].includes(element.type) &&
            discovery.test(metadata(element)) && safe(element) &&
            (!element.form || !element.getAttribute("formaction")));
    if (button) {
        const destination = button.form ? formProperty(button.form, "action") : null;
        setTimeout(() => { if (safe(button)) button.click(); }, 0);
        return { acted: true, destination, form: formShape(button.form) };
    }
    if (tabs.length) return activate(tabs.slice(0, 3), element => tab(element) && inactive(element));
    if (pages.length) return activate([pages[0]], pagination);
    return { acted: false };
}
