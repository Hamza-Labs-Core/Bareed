import {
  $,
  $$,
  act,
  api,
  area,
  base,
  click,
  close,
  dialog,
  esc,
  field,
  initials,
  input,
  notify,
  state,
  submit,
} from "./ui.js";
import {
  calendarControls,
  calendarQuery,
  selectedCalendar,
  recurrenceForm,
  wireRecurrence,
  readRecurrence,
} from "./calendar.js";

let agendaRequest = 0;

function dateOf(part) {
  if (!part?.dateTime) return new Date();
  let s = part.dateTime;
  if (
    (part.timeZone === "UTC" || !part.timeZone) &&
    !/(Z|[+-]\d\d:\d\d)$/.test(s)
  )
    s += "Z";
  return new Date(s);
}
function localTime(d) {
  return new Date(d.getTime() - d.getTimezoneOffset() * 60000)
    .toISOString()
    .slice(0, 16);
}
const title = (kind, m) =>
  kind === "people" ? m.displayName : kind === "tasks" ? m.title : m.subject;
export async function showItems(kind) {
  const aid = state.account.id;
  const ticket = kind === "calendar" ? ++agendaRequest : 0;
  const container = $("#" + kind + "View"),
    list = $(".simple-list", container);
  list.textContent = "Loading…";
  if (kind === "calendar") await calendarControls(() => showItems("calendar"));
  if (
    state.account.id !== aid ||
    (kind === "calendar" && ticket !== agendaRequest)
  )
    return;
  const { items, source } = await api(
    base() + "/items/" + kind + (kind === "calendar" ? calendarQuery() : ""),
  );
  if (
    state.account.id !== aid ||
    (kind === "calendar" && ticket !== agendaRequest)
  )
    return;
  if (kind === "calendar")
    items.sort((a, b) => dateOf(a.start) - dateOf(b.start));
  $(".module-sub", container).textContent =
    source +
    (kind === "calendar" && state.account.provider === "outlook"
      ? " · Past 90 days and next year"
      : "");
  list.innerHTML =
    items
      .map((m, i) => {
        const detail =
          kind === "people"
            ? m.emailAddresses?.map((a) => a.address).join(", ")
            : kind === "calendar"
              ? dateOf(m.start).toLocaleString() +
                " – " +
                dateOf(m.end).toLocaleTimeString([], {
                  hour: "2-digit",
                  minute: "2-digit",
                }) +
                " · " +
                (m.location?.displayName || "")
              : (m.status === "completed" ? "Completed" : "Open") +
                (m.dueDateTime
                  ? " · Due " + m.dueDateTime.dateTime.slice(0, 10)
                  : "");
        const icon =
          kind === "people"
            ? '<span class="avatar">' +
              esc(initials(m.displayName || "?")) +
              "</span>"
            : kind === "calendar"
              ? '<span class="badge badge-calendar">' +
                esc(
                  dateOf(m.start).toLocaleDateString([], {
                    month: "short",
                    day: "numeric",
                  }),
                ) +
                "</span>"
              : '<button class="task-check ' +
                (m.status === "completed" ? "done" : "") +
                '" data-task="' +
                i +
                '" aria-label="Toggle completion">' +
                (m.status === "completed" ? "✓" : "") +
                "</button>";
        return (
          '<div class="simple-item"><div class="simple-item-left">' +
          icon +
          '<div><div class="simple-item-title">' +
          esc(title(kind, m)) +
          (m.seriesMasterId ? " · Recurring" : "") +
          '</div><div class="simple-item-sub">' +
          esc(detail) +
          '</div></div></div><button class="tool-btn" data-item="' +
          i +
          '">' +
          (kind === "calendar" && !selectedCalendar().canEdit
            ? "View"
            : "Edit") +
          "</button></div>"
        );
      })
      .join("") || "<p>No items yet.</p>";
  const badge = $('.app-tab[data-module="' + kind + '"] .badge');
  if (badge) badge.textContent = items.length;
  for (const b of $$("[data-item]", list))
    click(
      '[data-item="' + b.dataset.item + '"]',
      () => editItem(kind, items[+b.dataset.item]),
      list,
    );
  for (const b of $$("[data-task]", list))
    click(
      '[data-task="' + b.dataset.task + '"]',
      async () => {
        const m = items[+b.dataset.task];
        await api(base() + "/items/tasks", {
          id: m.id,
          title: m.title,
          done: m.status !== "completed",
        });
        await showItems(kind);
      },
      list,
    );
}
export function editItem(kind, m = {}, scope = "") {
  const cq = kind === "calendar" ? calendarQuery() : "";
  if (kind === "calendar" && !selectedCalendar().canEdit) {
    dialog(
      m.subject || "Calendar event",
      "<p>" +
        esc(dateOf(m.start).toLocaleString()) +
        " – " +
        esc(dateOf(m.end).toLocaleString()) +
        "</p><p>" +
        esc(m.location?.displayName) +
        "</p><p>Read-only calendar</p>",
    );
    return;
  }
  if (
    kind === "calendar" &&
    m.seriesMasterId &&
    !scope &&
    m.isOrganizer !== false
  ) {
    dialog(
      "Edit recurring event",
      "<p>" +
        esc(m.subject) +
        " · " +
        esc(dateOf(m.start).toLocaleString()) +
        "</p><div class='actions'>" +
        act("oneEvent", "This occurrence") +
        act("wholeSeries", "Entire series") +
        "</div>",
    );
    click("#oneEvent", () => editItem(kind, m, "one"));
    click("#wholeSeries", async () =>
      editItem(
        kind,
        await api(
          base() +
            "/calendar-series/" +
            encodeURIComponent(m.seriesMasterId) +
            cq,
        ),
        "series",
      ),
    );
    return;
  }
  let form = "";
  if (kind === "people")
    form =
      field("Name", input("name", m.displayName, "text", true)) +
      field(
        "Email addresses, separated by commas",
        input(
          "email",
          m.emailAddresses?.map((e) => e.address).join(", "),
          "text",
          true,
        ),
      ) +
      field("Company", input("company", m.companyName));
  else {
    form = field("Title", input("title", title(kind, m), "text", true));
    if (kind === "calendar")
      form +=
        field(
          "Starts",
          input("start", localTime(dateOf(m.start)), "datetime-local", true),
        ) +
        field(
          "Ends",
          input(
            "end",
            localTime(m.end ? dateOf(m.end) : new Date(Date.now() + 3600000)),
            "datetime-local",
            true,
          ),
        ) +
        field("Location", input("location", m.location?.displayName));
    else
      form +=
        field(
          "Due date",
          input("due", m.dueDateTime?.dateTime?.slice(0, 10), "date"),
        ) +
        '<label class="check"><input name="done" type="checkbox" ' +
        (m.status === "completed" ? "checked" : "") +
        "> Completed</label>";
    if (kind === "calendar" && !m.id && state.account.provider === "outlook") {
      form +=
        field("Invite attendees by email", input("attendees")) +
        "<p>Saving a meeting with attendees sends invitations.</p>";
    }
    if (kind === "calendar" && scope !== "one") form += recurrenceForm(m);
    if (
      kind === "calendar" &&
      m.id &&
      m.isOrganizer === false &&
      state.account.provider === "outlook"
    ) {
      dialog(
        "Meeting invitation",
        "<h3>" +
          esc(m.subject) +
          "</h3><p>" +
          esc(dateOf(m.start).toLocaleString()) +
          " · " +
          esc(m.organizer?.emailAddress?.address) +
          "</p>" +
          field("Reply to organizer", area("comment", "", 2)) +
          '<div class="actions">' +
          act("accept", "Accept", true) +
          act("tentativelyAccept", "Tentative") +
          act("decline", "Decline") +
          "</div>",
      );
      for (const response of ["accept", "tentativelyAccept", "decline"])
        click("#" + response, async () => {
          await api(
            base() + "/calendar/" + encodeURIComponent(m.id) + "/respond" + cq,
            { response, comment: $("[name=comment]").value },
          );
          close();
          await showItems(kind);
        });
      return;
    }
  }
  dialog(
    (m.id ? "Edit " : "New ") +
      {
        people: "contact",
        tasks: "task",
        calendar:
          scope === "series"
            ? "series"
            : scope === "one"
              ? "occurrence"
              : "event",
      }[kind],
    '<form id="itemForm">' +
      form +
      '<div class="actions"><button class="send-btn">Save</button>' +
      (m.id ? act("deleteItem", "Delete") : "") +
      "</div></form>",
  );
  if (kind === "calendar" && scope !== "one")
    wireRecurrence($("#itemForm"), !m.recurrence);
  submit($("#itemForm"), async (d) => {
    if (kind === "calendar") {
      d.start = new Date(d.start).toISOString();
      d.end = new Date(d.end).toISOString();
      if (scope === "one") d.occurrenceDate = m.occurrenceDate;
      else {
        const rec = readRecurrence($("#itemForm"));
        if (rec || m.recurrence) d.recurrence = rec;
      }
    }
    await api(base() + "/items/" + kind + cq, { ...d, id: m.id });
    close();
    await showItems(kind);
  });
  click("#deleteItem", async () => {
    if (
      confirm(
        scope === "series"
          ? "Delete the entire recurring series?"
          : "Delete this item?",
      )
    ) {
      await api(
        base() +
          "/items/" +
          kind +
          "/" +
          encodeURIComponent(m.id) +
          cq +
          (scope === "one" && m.occurrenceDate
            ? "&occurrenceDate=" + encodeURIComponent(m.occurrenceDate)
            : ""),
        {},
        "DELETE",
      );
      close();
      await showItems(kind);
    }
  });
}
