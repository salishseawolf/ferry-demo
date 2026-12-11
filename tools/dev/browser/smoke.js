// Checks the app end to end against the offline stack (`mise run
// dev:offline`, whose fake WSF has Edmonds / Kingston's schedule and the
// boats' saved positions), at desk and phone sizes: no page errors, the
// finder finds a boat, Kingston's timetable has sailings, arrival
// advice and a next sailing, and Edmonds / Kingston's schedule opens for a
// day picked ahead, and planning a trip offers ways to go, with a stop on
// the way, there and back, arriving by a time, with a drive between
// boats, to and from SeaTac, and shared by link. Then again without
// WebGPU: the flat map, over the baked basemap if there is one (`mise run
// tiles:basemap`), and a note offering it back when WebGPU is asked for in the debug panel; and
// without a 2D canvas either: the boats listed by route in the map's
// place, a click on one bringing it up in the finder. With a map, its
// momentum, and on phones touch too (touch.js). Exits non-zero if
// anything's missing.
const { open, find, wait } = require("./app");
const { checkTouch, checkSheet, checkGlide } = require("./touch");

(async () => {
  let failed = 0;
  const check = (what, ok, detail = "") => {
    console.log(`${ok ? "ok  " : "FAIL"} ${what}${detail ? `: ${detail}` : ""}`);
    if (!ok) failed++;
  };
  const runs = [
    { phone: false, webgpu: true },
    { phone: true, webgpu: true },
    { phone: false, webgpu: false },
    { phone: true, webgpu: false },
    { phone: false, webgpu: false, canvas2d: false },
  ];
  for (const { phone, webgpu, canvas2d = true } of runs) {
    const size = (phone ? "phone" : "desk") + (webgpu ? "" : canvas2d ? " without WebGPU" : " without a map");
    const { browser, page, errors } = await open({ phone, webgpu, canvas2d });
    const listed = await page.evaluate(() => ({
      pane: !document.getElementById("no-map").hidden,
      canvas: getComputedStyle(document.getElementById("world")).display !== "none",
      flat: document.body.classList.contains("flat-map"),
      boats: document.querySelectorAll("#no-map-list [data-vessel]").length,
      routes: document.querySelectorAll("#no-map-list [data-route]").length,
    }));
    if (webgpu) {
      check(`${size}: the GPU's map`, listed.canvas && !listed.pane && !listed.flat);
    } else if (canvas2d) {
      check(`${size}: the flat map`, listed.canvas && !listed.pane && listed.flat);
      // The middle of the map drawn: the basemap there, not the background.
      const middle = await page.evaluate(() => {
        const c = document.getElementById("world");
        return [...c.getContext("2d").getImageData(c.width / 2, c.height / 2, 1, 1).data];
      });
      check(`${size}: the basemap drawn`, middle.join() !== "13,16,22,255", middle.join());
      // Asking for WebGPU in the debug panel: a note, and its button back.
      const note = async () => page.evaluate(() => !document.getElementById("map-error").hidden);
      await page.evaluate(() => document.querySelector("input[name=mode][value=webgpu]").click());
      await wait(1500);
      const noted = await note();
      await page.evaluate(() => document.getElementById("map-error-switch").click());
      await wait(2500);
      const back = await page.evaluate(() => document.body.classList.contains("flat-map"));
      check(`${size}: asking for WebGPU says it can't`, noted);
      check(`${size}: and its button goes back to the flat map`, back && !(await note()));
    } else {
      check(`${size}: the list, not the map`, listed.pane && !listed.canvas);
      check(`${size}: boats by route`, listed.boats > 0 && listed.routes > 0, `${listed.boats} boats, ${listed.routes} routes`);
      const name = await page.$eval("#no-map-list [data-vessel] b", (b) => b.textContent.split(" · ")[0]);
      await page.click("#no-map-list [data-vessel]");
      await wait(1500);
      const shown = await page.$eval("#finder-input", (i) => i.value);
      const open = await page.$("#finder-list .hit.selected");
      check(`${size}: a boat clicked comes up in the finder`, shown === name && !!open, shown);
    }
    if (phone && canvas2d) await checkTouch(page, check, size);
    if (canvas2d) await checkGlide(page, check, size, phone);
    await find(page, "walla walla");
    const boats = await page.$$eval("#finder-list .hit .name", (n) => n.map((e) => e.textContent));
    check(`${size}: finds a boat`, boats.some((b) => /Walla Walla/.test(b)), boats.slice(0, 3).join(", "));
    await find(page, "kingston");
    const table = await page.evaluate(() => {
      const rows = [...document.querySelectorAll("#finder-list .hit.selected .timetable li:not(.head):not(.day)")];
      return {
        rows: rows.length,
        advice: rows.filter((r) => r.querySelector(".advice")?.textContent).length,
        next: rows.filter((r) => r.classList.contains("next")).length,
      };
    });
    check(`${size}: Kingston's timetable has sailings`, table.rows > 0, `${table.rows} rows`);
    check(`${size}: they have arrival advice`, table.advice > 0, `${table.advice} with advice`);
    check(`${size}: one is next`, table.next === 1 || table.rows === 0, `${table.next} next`);
    // Older sailings, where there are any: there and back.
    const older = await page.$("#finder-list .hit.selected .older-link");
    if (older) {
      await page.evaluate(() => document.querySelector("#finder-list .hit.selected .older-link").click());
      await wait(2500);
      const opened = await page.$$eval("#finder-page-rows li:not(.head):not(.day)", (r) => r.length);
      const shown = await page.$eval("#finder-page", (p) => !p.hidden);
      check(`${size}: older sailings open`, shown && opened > 0, `${opened} rows`);
      await page.click("#finder-page-back");
      await wait(300);
      check(`${size}: back to the details`, await page.$eval("#finder-page", (p) => p.hidden));
    }
    // Another day's schedule, from a route's details: there and back.
    await find(page, "edmonds / kingston");
    const picked = await page.evaluate(() => {
      const input = document.querySelector("#finder-list .hit.selected .day-pick input");
      if (!input) return null;
      const day = new Date(`${input.min}T12:00:00Z`);
      day.setUTCDate(day.getUTCDate() + 5);
      input.value = day.toISOString().slice(0, 10);
      input.dispatchEvent(new Event("change", { bubbles: true }));
      return { value: input.value, min: input.min, max: input.max };
    });
    check(`${size}: a route offers another day`, !!picked && picked.max > picked.min, JSON.stringify(picked));
    if (picked) {
      await wait(2500);
      const day = await page.evaluate(() => ({
        shown: !document.getElementById("finder-page").hidden,
        title: document.getElementById("finder-page-title").textContent,
        rows: document.querySelectorAll("#finder-page-body .timetable li:not(.head)").length,
        picker: document.querySelector("#finder-page-body .day-pick input")?.value,
      }));
      const ok = day.shown && day.rows > 0 && day.picker === picked.value;
      check(`${size}: its schedule for that day opens`, ok, `${day.title}, ${day.rows} rows`);
      await page.click("#finder-page-back");
      await wait(300);
      check(`${size}: and back`, await page.$eval("#finder-page", (p) => p.hidden));
    }
    // Planning a trip: the route button, where from and to, nothing until
    // Plan is pressed, ways to go for tomorrow, one chosen, a stop with a stay on the way, and a round
    // trip; then back to searching.
    // The roads of drives between terminals: on, and toggled off and on
    // again in the map settings.
    if (canvas2d) {
      const roads = await page.evaluate(async () => {
        const box = document.getElementById("layer-roads");
        const on = box?.checked;
        box.click();
        await new Promise((r) => setTimeout(r, 300));
        const off = !box.checked;
        box.click();
        return on && off && box.checked;
      });
      check(`${size}: the drive connections layer toggles`, roads);
    }
    await page.click("#mode-plan");
    await wait(500);
    const planning = await page.evaluate(() => ({
      on: document.getElementById("finder").classList.contains("planning"),
      row: document.querySelector("#finder-list .hit.selected .row")?.textContent,
    }));
    check(`${size}: the route button plans a trip`, planning.on && /Plan a trip/.test(planning.row), planning.row);
    const field = (name, value) => page.evaluate((name, value) => {
      const el = document.querySelector(`#finder-list .hit.selected [data-plan="${name}"]`);
      if (!el) return null;
      if (value === "+1") {
        const day = new Date(`${el.min}T12:00:00Z`);
        day.setUTCDate(day.getUTCDate() + 1);
        value = day.toISOString().slice(0, 10);
      }
      el.value = value;
      el.dispatchEvent(new Event("change", { bubbles: true }));
      return value;
    }, name, value);
    // A terminal field, typed into (fuzzily) and its best match taken
    // with Enter, as a person would.
    const pick = async (name, typed) => {
      await page.click(`#finder-list .hit.selected [data-pick="${name}"]`);
      await page.keyboard.type(typed);
      await wait(150);
      await page.keyboard.press("Enter");
    };
    const press = (action) => page.evaluate((action) =>
      document.querySelector(`#finder-list .hit.selected [data-plan-action="${action}"]`)?.click(), action);
    // The ways to go, but the other ways (by other ferries).
    const options = () => page.evaluate(() => [...document.querySelectorAll("#finder-list .hit.selected .plan-options:not(.plan-alternates) > .plan-option")].map((o) => ({
      chosen: o.classList.contains("chosen"),
      ferries: o.querySelectorAll(".steps .ferry").length,
      stops: o.querySelectorAll(".steps .stop").length,
      drives: o.querySelectorAll(".steps .drive").length,
      airport: [...o.querySelectorAll(".steps .drive")].some((d) => /Drive to SeaTac Airport/.test(d.textContent)),
      fromAirport: [...o.querySelectorAll(".steps .start")].some((d) => /Leave SeaTac Airport/.test(d.textContent)),
      stay: !!o.querySelector(".turn"),
      when: o.querySelector(".when")?.textContent,
    })));
    // Fauntleroy to Vashon Island.
    await pick("from", "fntlry");
    await wait(300);
    await pick("to", "vashon");
    await wait(300);
    const title = await page.$eval("#finder-list .hit.selected .name", (n) => n.textContent);
    check(`${size}: from and to name the trip`, title === "Fauntleroy → Vashon Island", title);
    const tomorrow = await field("date", "+1");
    await wait(500);
    // Nothing's planned until the Plan button is pressed.
    const waiting = await options();
    check(`${size}: nothing planned before Plan`, waiting.length === 0, `${waiting.length} ways`);
    await press("plan");
    await wait(2500);
    let ways = await options();
    const folded = await page.evaluate(() => ({
      shown: document.querySelector("#finder-list .hit.selected .plan-options")?.children.length,
      more: document.querySelector("#finder-list .hit.selected .plan-more summary")?.textContent,
    }));
    check(`${size}: two ways shown, more folded`, folded.shown === Math.min(ways.length, 2) && (ways.length <= 2 || /^Show \d+ more$/.test(folded.more ?? "")), JSON.stringify(folded));
    const planned = await page.evaluate(() => location.hash);
    check(`${size}: the address is the plan`, /^#trip\?from=9&to=22&date=[\d-]+&plan=1&way=0$/.test(planned), planned);
    check(`${size}: ways to go tomorrow`, ways.length > 0 && ways[0].chosen && ways[0].ferries > 0, `${tomorrow}: ${ways.map((w) => w.when).join(", ")}`);
    if (ways.length > 1) {
      await page.evaluate(() => document.querySelectorAll("#finder-list .hit.selected .plan-option")[1].click());
      await wait(500);
      ways = await options();
      check(`${size}: another way chosen`, ways[1].chosen && !ways[0].chosen);
      const address = await page.evaluate(() => location.hash);
      check(`${size}: the address follows the way chosen`, /^#trip\?from=9&to=22&date=[\d-]+&plan=1&way=1$/.test(address), address);
      // Shared by link: copied and in the address bar; opened afresh, the
      // same plan, the same way chosen.
      await press("share");
      await wait(300);
      const hash = await page.evaluate(() => location.hash);
      check(`${size}: a link to the plan`, /^#trip\?from=9&to=22&date=[\d-]+&plan=1&way=1$/.test(hash), hash);
      const shared = await open({ phone, webgpu, canvas2d, fragment: hash });
      await wait(3000);
      const opened = await shared.page.evaluate(() => ({
        title: document.querySelector("#finder-list .hit.selected .name")?.textContent,
        chosen: [...document.querySelectorAll("#finder-list .hit.selected .plan-option")].findIndex((o) => o.classList.contains("chosen")),
      }));
      check(`${size}: the link opens the plan`, opened.title === "Fauntleroy → Vashon Island" && opened.chosen === 1, JSON.stringify(opened));
      check(`${size}: no page errors opening it`, shared.errors.length === 0, shared.errors.slice(0, 2).join(" | "));
      await shared.browser.close();
    }
    // At Vashon by 10 AM: every way lands by then. The time typed (AM
    // until flipped), its split-flap flipping to PM and back, and
    // moved to the start and back by the button between.
    await field("arrive_by_text", "10");
    await wait(300);
    const flap = () => page.evaluate(() => ({
      text: document.querySelector('#finder-list .hit.selected [data-plan-action="arrive_by_ampm"] .now')?.textContent,
      hour: document.querySelector('#finder-list .hit.selected [data-plan="arrive_by_text"]')?.value,
      start: document.querySelector('#finder-list .hit.selected [data-plan="after_text"]')?.value,
    }));
    await press("arrive_by_ampm");
    await wait(600);
    const flippedPm = await flap();
    await press("arrive_by_ampm");
    await wait(600);
    const flippedAm = await flap();
    check(`${size}: the AM/PM flap flips`, flippedPm.text === "PM" && flippedAm.text === "AM" && flippedAm.hour === "10:00", JSON.stringify([flippedPm, flippedAm]));
    await press("swap_times");
    await wait(300);
    const swapped = await flap();
    await press("swap_times");
    await wait(300);
    const back = await flap();
    check(`${size}: the time swaps ends`, swapped.start === "10:00" && swapped.hour === "" && back.hour === "10:00" && back.start === "", JSON.stringify([swapped, back]));
    await press("plan");
    await wait(2500);
    ways = await options();
    const minutes = (clock) => {
      const [, h, m, pm] = clock.match(/(\d+):(\d+)\s*(AM|PM)/);
      return ((+h % 12) + (pm === "PM" ? 12 : 0)) * 60 + +m;
    };
    const lands = ways.map((w) => minutes(w.when.split("→")[1]));
    check(`${size}: arriving by a time`, ways.length > 0 && lands.every((m) => m <= 600), ways.map((w) => w.when).join(", "));
    await field("arrive_by_text", "");
    // An hour at Southworth on the way.
    await press("add_stop");
    await wait(300);
    await pick("stop:0", "south");
    await wait(300);
    await field("stay:0", "60");
    await wait(300);
    await press("plan");
    await wait(2500);
    ways = await options();
    check(`${size}: a stop on the way`, ways.length > 0 && ways.every((w) => w.stops === 1), `${ways.length} ways, ${ways.map((w) => w.when).join(", ")}`);
    await press("remove_stop:0");
    await wait(300);
    await field("return", "stay");
    await wait(300);
    await press("plan");
    await wait(2500);
    ways = await options();
    check(`${size}: there and back`, ways.length > 0 && ways.every((w) => w.stay), `${ways.length} round trips`);
    // Kingston to Vashon Island: Edmonds' boat, a drive to Fauntleroy,
    // then Vashon's boat.
    await field("return", "one_way");
    await pick("from", "kngs");
    await wait(300);
    // Escape puts back what was chosen.
    await page.click(`#finder-list .hit.selected [data-pick="to"]`);
    await page.keyboard.type("edm");
    await page.keyboard.press("Escape");
    const kept = await page.$eval(`#finder-list .hit.selected [data-pick="to"]`, (e) => e.value);
    check(`${size}: Escape keeps the terminal chosen`, kept === "Vashon Island", kept);
    await page.keyboard.press("Tab");
    await wait(300);
    await press("plan");
    await wait(2500);
    ways = await options();
    const others = await page.evaluate(() => [...document.querySelectorAll("#finder-list .hit.selected .plan-alternates .via")].map((v) => v.textContent));
    check(`${size}: other ways`, others.some((v) => /Southworth/.test(v)), others.join(" | "));
    check(`${size}: a drive between boats`, ways.length > 0 && ways.every((w) => w.drives === 1), `${ways.length} ways, ${ways.map((w) => w.when).join(", ")}`);
    // Vashon Island to SeaTac: Fauntleroy's boat, then the drive; and a
    // drop-off there, straight back.
    await pick("from", "vashon");
    await wait(300);
    await press("to_airport");
    await wait(300);
    const toAirport = await page.$eval("#finder-list .hit.selected .name", (n) => n.textContent);
    await press("plan");
    await wait(2500);
    ways = await options();
    check(`${size}: to the airport`, toAirport === "Vashon Island → SeaTac Airport" && ways.length > 0 && ways.every((w) => w.airport), `${toAirport}: ${ways.map((w) => w.when).join(", ")}`);
    if (canvas2d) {
      await wait(1500);
      const icon = await page.evaluate(() => {
        const el = document.getElementById("airport");
        const r = el.getBoundingClientRect();
        return { shown: !el.hidden && r.width > 0, lit: el.classList.contains("lit"), x: r.x, y: r.y };
      });
      check(`${size}: SeaTac's icon, lit`, icon.shown && icon.lit, JSON.stringify(icon));
    }
    await field("return", "straight");
    await wait(300);
    await press("plan");
    await wait(2500);
    ways = await options();
    check(`${size}: a drop-off at the airport`, ways.length > 0 && ways.every((w) => w.stay && w.fromAirport), `${ways.length} round trips`);
    await field("return", "one_way");
    // And from SeaTac to Vashon Island: the drive to Fauntleroy first.
    await press("swap");
    await wait(300);
    const fromAirport = await page.$eval("#finder-list .hit.selected .name", (n) => n.textContent);
    await press("plan");
    await wait(2500);
    ways = await options();
    check(`${size}: from the airport`, fromAirport === "SeaTac Airport → Vashon Island" && ways.length > 0 && ways.every((w) => w.fromAirport), `${fromAirport}: ${ways.map((w) => w.when).join(", ")}`);
    await press("from_terminal");
    await wait(300);
    // A press on the map folds the trip away, as a pan does; its heading
    // brings it back.
    const isOpen = () => page.evaluate(() => document.getElementById("finder").classList.contains("open"));
    await page.evaluate(() => document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })));
    await wait(300);
    const putAway = !(await isOpen());
    await page.click("#plan-head");
    await wait(300);
    check(`${size}: the trip's heading brings it back`, putAway && (await isOpen()));
    await page.click("#mode-plan");
    await wait(500);
    const searching = await page.evaluate(() => !document.getElementById("finder").classList.contains("planning") && getComputedStyle(document.querySelector("#finder .field")).display !== "none");
    check(`${size}: and back to searching`, searching);
    if (phone) await checkSheet(page, check, size);
    check(`${size}: no page errors`, errors.length === 0, errors.slice(0, 3).join(" | "));
    await browser.close();
  }
  process.exit(failed ? 1 : 0);
})().catch((e) => {
  console.error(e.message);
  process.exit(1);
});
