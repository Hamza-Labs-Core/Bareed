# Calendar

Open **Calendar** with <kbd>Ctrl+2</kbd>.

Bareed syncs the calendar of Microsoft accounts, from about 4 months back to about 13 months ahead. For other accounts, choose **Manage calendars** to connect CalDAV. You can also save events on this computer without connecting an account. Removing the account deletes the events made in it. See [Accounts](02-accounts.md#what-you-lose-when-you-remove-an-account).

## Change the view

- Choose **Day**, **Work week**, **Week**, **Month** or **Agenda**, or press <kbd>1</kbd> to <kbd>5</kbd>.
- **Today** (<kbd>T</kbd>) returns to today. **Previous period** and **Next period** step back and forward.
- In **Month** and **Agenda**, the left and right arrow keys move one day and the up and down arrow keys move one week. In **Day**, **Work week** and **Week** they move through the hours: see [Use the hours with the keyboard](#use-the-hours-with-the-keyboard).
- Click a day in the small month calendar to go to it. Its year picker goes to any month of any year.

**Agenda** lists what is coming up. Choose **Load 30 more days** to see more.

## Show or hide a calendar

Under **Calendars**, click a calendar to show or hide its events. A hidden calendar still reminds you of its events.

The bell beside a calendar turns its reminders on or off. A struck-through bell means they are off. Calendars you had hidden before version 0.6.67 start with their reminders off.

**On this computer** holds the events you made without an account. They stay in view beside the account's events, and only on this computer. With a Microsoft account, you can add another one there: choose it as the **Calendar** of a new event.

## Use the hours with the keyboard

In **Day**, **Work week** and **Week**, press an arrow key to see where the keyboard is.

- The up and down arrow keys move by half an hour. The left and right arrow keys move by a day.
- <kbd>Enter</kbd> adds an event at that time, or opens the event that is there.
- <kbd>Delete</kbd> deletes the event that is there. Bareed asks first.
- <kbd>Esc</kbd> hides the marker.

## Move an event with the mouse

In **Day**, **Work week** and **Week**, drag an event to another time or day. It keeps its length, and a green outline shows where it lands, in steps of 15 minutes. Drag its bottom edge to change only when it ends.

An event of your own is saved as you let go. To put it back, choose **Undo move** in **Event actions**. When others are invited, or the event repeats, the form opens with the new time so that you can check it first.

## Show other time zones

Open **Calendar settings** and choose a **Second time zone**, **Third time zone** and **Fourth time zone**. Each gets a column of hours in **Day**, **Work week** and **Week**. Give a column a name of your own, such as *Cairo office*, or leave the name empty to see the city.

## Add an event

1. Press <kbd>Ctrl+N</kbd>, choose **New event**, or click a time slot.
2. Fill in **Subject**, **Start date (YYYY-MM-DD)**, **Starts (HH:MM)**, **End date (YYYY-MM-DD)**, **Ends (HH:MM)** and **Location**.
3. Choose **All day** for an event without a time.
4. Choose a **Reminder**.
5. To invite people, type addresses in **Invite people (email addresses, separated by commas)**. Bareed sends them the invitation, and tells them when you change or delete the event. This needs a connected mailbox.
6. With more than one calendar you can write to, choose the **Calendar**.
7. Choose **Save**.

To change an event, double-click it, or select it and choose **Edit**. Press <kbd>Delete</kbd> to delete it. Bareed asks first, and you cannot undo it.

### Repeating events

In the event form, choose **Daily**, **Weekly**, **Monthly** or **Yearly** in **Repeat**. You can also set how many days, weeks, months or years lie between two events, and a last date.

- For **Weekly**, press each weekday in **Repeat on**, for example Monday, Wednesday and Friday.
- For **Monthly** and **Yearly**, **Day in the month** offers the same date, or the first, second, third, fourth or last of the weekdays you pick. This is how you repeat an event on the second Tuesday or the last Friday.

When you change or delete a repeating event, choose what it is for: **This occurrence**, **This and following** or **Entire series**. **This and following** ends the old series and makes a new one from that date, so only the organizer can choose it. This works the same way in Microsoft and CalDAV calendars, and for events on this computer. In Microsoft and CalDAV calendars, **This and following** needs a connection.

### Online meetings

- To make an existing event a Teams meeting, edit it and choose **Microsoft Teams** in **Online meeting**. It appears when the Microsoft calendar offers Teams.
- For Google Meet, Zoom or another service, paste the address of the meeting in **Meeting link**.
- An event with a link shows **Join**, and the name of the service when Bareed knows it. Changing the event keeps its link, whichever service it is with.

## Invitations

Open the invitation email. Above the message, Bareed shows when and where the meeting is, who organizes it, and what is already in your calendar at that time.

- Choose **Accept**, **Tentative** or **Decline**. You can add a **Comment (optional)**, and choose whether to send a response to the organizer.
- Choose **Propose new time** to suggest another time. The organizer decides.
- You can also answer from the event in the calendar.

This works with every mailbox. With Gmail, IMAP and Proton, Bareed sends your answer by email from the address that was invited, and keeps the meeting in a calendar on this computer. It does not appear in your calendar on the web. When you are offline, the answer waits in the **Outbox**.

When the organizer changes a meeting, answer the new invitation to update your calendar. When they cancel it, open that email and choose **Remove from calendar**. Bareed never changes your calendar before you choose.

Above the message you also see how often the meeting repeats and who else is invited. Bareed warns you there when:

- Someone other than the organizer sent the invitation.
- The meeting repeats in a way that Bareed can't show. Only its first date then goes into your calendar.
- Your Proton account can't send from the address that was invited. Proton sends from the first address of the account only. You can still answer without a response to the organizer.

If the mail server takes your invitation for some people and not for others, Bareed keeps the event and tells you. When you save the event again, everyone gets an update of the same meeting.

## Invitations from people you don't know

Bareed keeps these out of your calendar and out of reminders until you answer. A bar offers **Review**. In the list, choose **Accept**, **Tentative** or **Decline**. Nothing changes on the server before you choose.

## Reminders

A reminder shows as a system notification and in a list in the window. Choose **Dismiss** for one, or **Dismiss all**. Reminders show only while Bareed is open.

## Categories and printing

- **Categorize** adds a color category to an event.
- **Print** (<kbd>Ctrl+P</kbd>) offers **Selected day** or **Selected week**. The page opens in your browser. Print it from there.

## Dates

- In English, the week starts on Monday. In Arabic, it starts on Sunday.
- To show Hijri dates, open **Settings** > **Language** and turn on **Hijri dates (Umm al-Qura)**.

## Share your calendar or add someone else's

In **Microsoft resources**, choose **Share my calendar**, select a calendar you own and enter one email address. Choose **Can view** or **Can edit**, then **Share**. To publish a link, choose **Publish a calendar in Outlook**. Check your account and select a calendar and level of detail in Outlook's shared calendar settings. Publish only if your organization allows it. Anyone with a public link may see what you publish.

With a work or school account you can keep someone else's calendar beside yours. In **Microsoft resources**, choose **Add a shared calendar**, enter the owner's address, and a name if you like. Bareed may ask for a permission first: choose **Enable Microsoft permissions**, then **Read shared calendars** or **Edit shared calendars**.

- The calendar appears under **Calendars** with its own color and switch.
- If the owner lets you edit, add, change, delete and answer events there as in your own calendar. The change goes to the owner's calendar. What you change offline waits and is sent later.
- If you may only look, the calendar says **(read-only)**.
- Events that the owner marked private show only as **Private appointment** with their time, unless the owner lets you see private items.
- If the owner takes the access back, Bareed tells you and removes the calendar's events and reminders from this computer. Nothing changes for its owner.
- Its events do not remind you until you turn on the bell.
- To rename, recolor or remove it, use **Manage calendars**. Nothing changes for its owner.

## Find a time and room

1. Open a timed meeting in a Microsoft work or school calendar. Set its start and end and enter required and optional attendees.
2. To include rooms, choose **Yes** for **Find rooms**. Enter a building name or minimum capacity to narrow the search. Bareed compares up to 200 matching rooms, and tells you when there are more.
3. In **Days to search**, stay close to the time you entered, or look through the same day, 3, 7 or 14 days. In **Hours to search**, keep to working hours or allow any hour.
4. Choose **Find times**. A board shows who is free and when, and **Availability by time** lists every answer. Unknown availability never counts as free. For a repeating meeting, Bareed compares its dates for up to a year too, and says on how many of them someone is busy. If the meeting goes on after that, it tells you the last date it compared. In someone else's calendar, Bareed looks at the owner's time instead of yours.
5. Press a free time on the board, or in **Suggested time and room** choose a time alone or a room and time. Times use the start time zone. If you change the participants or filters, run the search again.
6. Choose **Save**. Bareed checks the selected room again before sending the invitation. If it is busy or availability is unknown, choose another slot. Check the room's reply for final acceptance.

Use <kbd>Tab</kbd> and <kbd>Shift+Tab</kbd> to move between controls. Use the arrow keys to explore choices, <kbd>Enter</kbd> to choose and <kbd>Esc</kbd> to close the list or cancel the form.

## Import events or follow a calendar

Open **Manage calendars**, choose **Import, feeds, holidays, and weather**, then choose **Continue**.

- Choose **Import calendar file**, select **On this computer** or a writable Microsoft or CalDAV calendar, then choose an .ics file. Importing the same file again skips known event IDs and recurring instances. Bareed does not send invitations from imported files.
- Choose **Subscribe to calendar** and enter an HTTPS or webcal address you trust. While online, Bareed refreshes the calendar at startup and hourly. Choose **Disable** for that source to stop updates and remove its events. Events you added yourself stay in place.
- Choose **Country holidays** for selected fixed dates with English and Arabic names. These dates work offline and do not include every regional or movable holiday.

## Show the forecast

**Calendar forecast** starts off. Enter latitude and longitude separated by a comma, for example 30.04, 31.24 for Cairo. Bareed sends those coordinates to Open-Meteo and displays today's predicted high in Celsius in the calendar header. Clear both coordinates and save to stop requests.

## Work offline

With a Microsoft account you can add, change and delete events, contacts and tasks while you are offline. With a connected CalDAV calendar or CardDAV address book you can do the same with its events or contacts. You can also combine contacts: the extra contact is deleted only after the combined one is confirmed on the server. The change is saved on this computer at once, and goes to the server when the connection returns. The title bar shows how many changes are waiting.

If the same item also changed on the server, nothing is overwritten. The title bar shows a **sync conflict**, and the calendar, contacts or tasks button gets a dot. Choose the conflict to open **Offline sync**, compare the two versions, then choose one:

- **Keep my version** replaces the server's version with yours.
- **Keep server version** gives up your change.
- **Save my version as a copy** keeps the server's version and adds yours as a new item, without its attendees.

If you deleted the item, there is no copy to save, so only the first two choices appear.

Choose **Resolve** to finish. Microsoft checks the version of an event as it saves your change. It has no such check for contacts and tasks, so Bareed compares them with the server just before saving. A change made elsewhere in that moment can be missed.

Repeating events, room bookings, online meetings, cancellations with a note, and CalDAV events with attendees still need a connection.
