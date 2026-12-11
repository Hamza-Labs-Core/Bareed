import {
  $,
  $$,
  act,
  api,
  base,
  click,
  close,
  dialog,
  esc,
  field,
  guard,
  input,
  select,
  state,
  submit,
} from "./ui.js";

const calendars = new Map();
export const selectedCalendar = () =>
  calendars.get(state.account.id) || {
    id: "default",
    name: "Calendar",
    canEdit: true,
  };
export const calendarQuery = () =>
  "?" + new URLSearchParams({ calendar: selectedCalendar().id });
export async function calendarControls(reload) {
  const aid = state.account.id;
  const { calendars: list } = await api(base() + "/calendars");
  if (aid !== state.account.id) return;
  const current = list.find((c) => c.id === selectedCalendar().id) || list[0];
  calendars.set(aid, current);
  const header = $("#calendarView .module-header");
  if (!$("#calendarControls"))
    header.insertAdjacentHTML(
      "afterend",
      '<div id="calendarControls" class="actions"></div>',
    );
  $("#calendarControls").innerHTML =
    field(
      "Calendar",
      select(
        "calendarChoice",
        list.map((c) => [
          c.id,
          c.name +
            (c.owner?.address ? " · " + c.owner.address : "") +
            (c.canEdit ? "" : " · read only"),
        ]),
        current.id,
      ),
    ) +
    act("newCalendar", "New calendar") +
    (current.canShare && !state.account.paused
      ? act("sharing", "Sharing and permissions")
      : "");
  $("[data-add=calendar]").disabled =
    !current.canEdit ||
    (state.account.provider === "outlook" && state.account.paused);
  $("[name=calendarChoice]").onchange = guard(async (e) => {
    calendars.set(
      aid,
      list.find((c) => c.id === e.target.value),
    );
    await reload();
  });
  click("#newCalendar", () => {
    dialog(
      "New calendar",
      '<form id="newCalendarForm">' +
        field("Name", input("name", "", "text", true)) +
        '<button class="send-btn">Create</button></form>',
    );
    submit($("#newCalendarForm"), async (d) => {
      const r = await api(base() + "/calendars", d);
      calendars.set(aid, { id: r.id });
      close();
      await reload();
    });
  });
  click("#sharing", share);
}

const roleNames = {
  freeBusyRead: "Availability only",
  limitedRead: "Titles and locations",
  read: "Read all details",
  write: "Edit events",
  delegateWithoutPrivateEventAccess: "Delegate",
  delegateWithPrivateEventAccess: "Delegate including private events",
  none: "No access",
  custom: "Custom",
};
async function share() {
  const path = base() + "/calendar-access" + calendarQuery(),
    permissions = await api(path);
  if (path !== base() + "/calendar-access" + calendarQuery()) return;
  const options = (roles) => roles.map((r) => [r, roleNames[r] || r]);
  dialog(
    "Sharing · " + selectedCalendar().name,
    permissions
      .map(
        (p, i) =>
          '<div class="simple-item"><div>' +
          esc(
            p.emailAddress?.name ||
              p.emailAddress?.address ||
              "Calendar access",
          ) +
          "<p>" +
          esc(p.emailAddress?.address) +
          '</p></div><div class="actions">' +
          (p.allowedRoles?.some((r) => r !== p.role && r !== "custom")
            ? select(
                "role" + i,
                options([...new Set([p.role, ...p.allowedRoles.filter((r) => r !== "custom")])]),
                p.role,
              ) + act("saveRole" + i, "Update")
            : esc(roleNames[p.role] || p.role)) +
          (p.isRemovable ? act("removeRole" + i, "Remove") : "") +
          "</div></div>",
      )
      .join("") +
      '<form id="inviteShare"><h3>Share this calendar</h3>' +
      field("Recipient", input("email", "", "email", true)) +
      field(
        "Permission",
        select(
          "role",
          options(["read", "write"]),
          "read",
        ),
      ) +
      '<button class="send-btn">Send sharing invitation</button></form>',
  );
  permissions.forEach((p, i) => {
    click("#saveRole" + i, async () => {
      const role = $("[name=role" + i + "]").value;
      if (role === p.role) return;
      await api(
        path,
        { id: p.id, role },
        "PATCH",
      );
      await share();
    });
    click("#removeRole" + i, async () => {
      if (confirm("Remove this calendar permission?")) {
        await api(path, { id: p.id }, "DELETE");
        await share();
      }
    });
  });
  submit($("#inviteShare"), async (data) => {
    await api(path, data);
    await share();
  });
}

const days = [
  "sunday",
  "monday",
  "tuesday",
  "wednesday",
  "thursday",
  "friday",
  "saturday",
];
const types = [
  ["none", "Does not repeat"],
  ["daily", "Daily"],
  ["weekly", "Weekly"],
  ["absoluteMonthly", "Monthly on a date"],
  ["relativeMonthly", "Monthly by weekday"],
  ["absoluteYearly", "Yearly on a date"],
  ["relativeYearly", "Yearly by weekday"],
];
export function recurrenceForm(m) {
  const p = m.recurrence?.pattern || {},
    r = m.recurrence?.range || {};
  let stamp = m.start?.dateTime;
  if (stamp && !/(Z|[+-]\d\d:\d\d)$/.test(stamp)) stamp += "Z";
  const start = new Date(stamp || Date.now());
  const timezone =
    r.recurrenceTimeZone ||
    m.originalStartTimeZone ||
    Intl.DateTimeFormat().resolvedOptions().timeZone ||
    "UTC";
  return (
    field("Repeat", select("repeat", types, p.type || "none")) +
    '<div id="repeatFields">' +
    field(
      "Repeat every (interval)",
      input("interval", p.interval || 1, "number"),
    ) +
    '<div id="weekdays">' +
    days
      .map(
        (day) =>
          '<label class="check"><input type="checkbox" name="weekday" value="' +
          day +
          '" ' +
          ((p.daysOfWeek || [days[start.getDay()]]).includes(day)
            ? "checked"
            : "") +
          "> " +
          day +
          "</label>",
      )
      .join("") +
    "</div>" +
    '<div id="weekStart">' +
    field(
      "Week starts on",
      select("weekStart", days, p.firstDayOfWeek || "sunday"),
    ) +
    "</div>" +
    '<div id="weekIndex">' +
    field(
      "Which occurrence",
      select(
        "weekIndex",
        ["first", "second", "third", "fourth", "last"],
        p.index || "first",
      ),
    ) +
    "</div>" +
    '<div id="monthDay">' +
    field(
      "Day of month",
      input("monthDay", p.dayOfMonth || start.getDate(), "number"),
    ) +
    "</div>" +
    '<div id="yearMonth">' +
    field(
      "Month",
      select(
        "yearMonth",
        Array.from({ length: 12 }, (_, i) => [
          String(i + 1),
          new Date(2020, i, 1).toLocaleString(undefined, { month: "long" }),
        ]),
        String(p.month || start.getMonth() + 1),
      ),
    ) +
    "</div>" +
    field("Series time zone", input("seriesZone", timezone)) +
    field(
      "Series ends",
      select(
        "rangeType",
        [
          ["noEnd", "Never"],
          ["endDate", "On a date"],
          ["numbered", "After a number of occurrences"],
        ],
        r.type || "noEnd",
      ),
    ) +
    '<div id="untilDate">' +
    field("Last date", input("untilDate", r.endDate, "date")) +
    "</div>" +
    '<div id="numbered">' +
    field(
      "Number of occurrences",
      input("numbered", r.numberOfOccurrences || 10, "number"),
    ) +
    "</div></div>"
  );
}
export function wireRecurrence(form, useStartDefaults) {
  if (useStartDefaults) {
    const f = form.elements;
    const customized = new Set();
    form.addEventListener("change", (event) => customized.add(event.target.name));
    const updateDefaults = () => {
      const start = new Date(f.start.value);
      if (Number.isNaN(start.getTime())) return;
      if (!customized.has("weekday"))
        for (const day of f.weekday)
          day.checked = day.value === days[start.getDay()];
      if (!customized.has("monthDay")) f.monthDay.value = start.getDate();
      if (!customized.has("yearMonth")) f.yearMonth.value = start.getMonth() + 1;
      if (!customized.has("weekIndex"))
        f.weekIndex.value = ["first", "second", "third", "fourth", "last"][
          Math.floor((start.getDate() - 1) / 7)
        ];
    };
    f.start.addEventListener("input", updateDefaults);
    updateDefaults();
  }
  const update = () => {
    const type = form.elements.repeat.value,
      r = form.elements.rangeType.value;
    for (const [id, show] of Object.entries({
      repeatFields: type !== "none",
      weekdays: type === "weekly" || type.startsWith("relative"),
      weekStart: type === "weekly",
      weekIndex: type.startsWith("relative"),
      monthDay: type.startsWith("absolute"),
      yearMonth: type.endsWith("Yearly"),
      untilDate: r === "endDate",
      numbered: r === "numbered",
    }))
      $("#" + id).hidden = !show;
  };
  form.elements.repeat.onchange = update;
  form.elements.rangeType.onchange = update;
  update();
}
export function readRecurrence(form) {
  const f = form.elements,
    type = f.repeat.value;
  if (type === "none") return null;
  const pattern = { type, interval: Number(f.interval.value) };
  if (type === "weekly" || type.startsWith("relative"))
    pattern.daysOfWeek = $$("[name=weekday]:checked", form).map((x) => x.value);
  if (type === "weekly") pattern.firstDayOfWeek = f.weekStart.value;
  if (type.startsWith("relative")) pattern.index = f.weekIndex.value;
  if (type.startsWith("absolute"))
    pattern.dayOfMonth = Number(f.monthDay.value);
  if (type.endsWith("Yearly")) pattern.month = Number(f.yearMonth.value);
  const range = {
    type: f.rangeType.value,
    recurrenceTimeZone: f.seriesZone.value,
  };
  if (range.type === "numbered")
    range.numberOfOccurrences = Number(f.numbered.value);
  if (range.type === "endDate") range.endDate = f.untilDate.value;
  return { pattern, range };
}
