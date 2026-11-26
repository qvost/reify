// Inspect structure only: never populate, focus, click, or submit a control.
() => Array.from(document.forms).slice(0, 16).flatMap(form => {
    const action = new URL(form.action, location.href);
    if (form.method.toLowerCase() !== "post" || action.origin !== location.origin ||
        !["http:", "https:"].includes(action.protocol) || action.username || action.password ||
        form.enctype.toLowerCase() !== "application/x-www-form-urlencoded") return [];
    const controls = Array.from(form.elements);
    if (controls.length > 128 || controls.some(c => c.type === "file" || c.type === "password")) return [];
    const fields = Object.create(null);
    for (const control of controls) {
        if (!control.name || control.name.length > 256 || control.matches(":disabled") ||
            ["submit", "button", "reset", "image"].includes(control.type)) continue;
        // Keep names/types, never live values or hidden credential defaults.
        const value = control.multiple ? [""] : "";
        if (Object.hasOwn(fields, control.name)) {
            fields[control.name] = [fields[control.name]].flat().concat(value);
        } else fields[control.name] = value;
    }
    return Object.keys(fields).length ? [{url: action.href, fields}] : [];
})
