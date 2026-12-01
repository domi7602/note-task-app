package com.vaultnotes.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.graphics.drawable.Icon;
import android.media.AudioAttributes;
import android.media.RingtoneManager;
import android.net.Uri;
import android.os.PowerManager;
import android.service.notification.StatusBarNotification;
import android.util.Log;

import org.json.JSONArray;
import org.json.JSONObject;

import java.util.ArrayList;
import java.util.Calendar;
import java.util.Iterator;
import java.util.List;
import java.util.Locale;

public class ReminderReceiver extends BroadcastReceiver {
    public static final String CHANNEL_ID = "vaultnotes_reminders";
    public static final String ALARM_CHANNEL_ID = "vaultnotes_alarms_v2";

    public static final int REMINDER_KIND_TASK = 0;
    public static final int REMINDER_KIND_EVENT = 1;

    public static final int RECURRENCE_NONE = 0;
    public static final int RECURRENCE_DAILY = 1;
    public static final int RECURRENCE_WEEKLY = 2;
    public static final int RECURRENCE_MONTHLY = 3;
    public static final int RECURRENCE_DAYS = 4;
    private static final int ALL_WEEKDAYS_MASK = 0x7F;

    public static final String EXTRA_REMINDER_KIND = "reminder_kind";
    public static final String EXTRA_EVENT_ID = "event_id";
    public static final String EXTRA_TASK_ID = "task_id";
    public static final String EXTRA_TITLE = "title";
    public static final String EXTRA_LEAD_MIN = "lead_min";
    public static final String EXTRA_IS_DE = "is_de";
    public static final String EXTRA_IS_ALARM = "is_alarm";

    public static final String ACTION_ALARM_STOP = "com.vaultnotes.app.ACTION_ALARM_STOP";
    public static final String ACTION_ALARM_SNOOZE = "com.vaultnotes.app.ACTION_ALARM_SNOOZE";
    public static final String ACTION_ALARM_STOPPED = "com.vaultnotes.app.ALARM_STOPPED";

    // Disjoint 3-bit kind tags in bits 28..30 to prevent Notification / PendingIntent ID collisions.
    public static final int KIND_ALARM_TRIGGER = 1;
    public static final int KIND_ALARM_CLOCK_UI = 2;
    public static final int KIND_REMINDER_NOTIF = 3;
    public static final int KIND_ALARM_NOTIF = 4;
    public static final int KIND_ALARM_STOP = 5;
    public static final int KIND_ALARM_SNOOZE = 6;
    public static final int KIND_EVENT_TRIGGER = 7;

    private static final String PREFS_NAME = "vaultnotes_alarm_state";
    private static final String EVENT_MIRROR_PREFIX = "event:";
    private static final String KEY_ACTIVE_ALARM_TASK_ID = "active_alarm_task_id";
    private static final String KEY_ACTIVE_ALARM_IDS = "active_alarm_ids";
    private static final String KEY_SCHEDULED_ALARMS = "scheduled_alarms";
    private static final Object STATE_LOCK = new Object();

    private static final int BRAND_COLOR = 0xFF9B7EDE;

    public static int scopedId(int kind, long taskId) {
        long nonNeg = taskId >= 0 ? taskId : -taskId;
        int low = (int) ((nonNeg ^ (nonNeg >>> 28)) & 0x0FFFFFFFL);
        return ((kind & 0x7) << 28) | low;
    }

    /** Eigener negativer ID-Raum, damit Events niemals mit Task-IDs kollidieren. */
    public static int eventScopedId(int kind, long eventId) {
        int scoped = scopedId(kind, eventId);
        return scoped == 0 ? -1 : -scoped;
    }

    private static String scheduledMirrorKey(int reminderKind, long id) {
        return reminderKind == REMINDER_KIND_EVENT
                ? EVENT_MIRROR_PREFIX + id
                : String.valueOf(id);
    }

    private static Context storageContext(Context context) {
        Context appCtx = context.getApplicationContext();
        if (appCtx == null) {
            appCtx = context;
        }
        return appCtx.createDeviceProtectedStorageContext();
    }

    private static SharedPreferences statePrefs(Context context) {
        return storageContext(context).getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE);
    }

    private static boolean isSystemGerman() {
        return "de".equalsIgnoreCase(Locale.getDefault().getLanguage());
    }

    public static void ensureChannel(Context context) {
        NotificationManager nm = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm == null) return;
        boolean de = isSystemGerman();
        String name = de ? "VaultNotes Erinnerungen" : "VaultNotes Reminders";
        String desc = de ? "Aufgaben- und Terminerinnerungen" : "Task & appointment reminders";

        NotificationChannel existing = nm.getNotificationChannel(CHANNEL_ID);
        if (existing == null) {
            NotificationChannel channel = new NotificationChannel(
                    CHANNEL_ID,
                    name,
                    NotificationManager.IMPORTANCE_HIGH
            );
            channel.setDescription(desc);
            channel.enableVibration(true);
            channel.setLockscreenVisibility(Notification.VISIBILITY_PRIVATE);
            nm.createNotificationChannel(channel);
        } else {
            existing.setName(name);
            existing.setDescription(desc);
            nm.createNotificationChannel(existing);
        }
    }

    public static void ensureAlarmChannel(Context context) {
        NotificationManager nm = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm == null) return;
        if (nm.getNotificationChannel("vaultnotes_alarms") != null) {
            nm.deleteNotificationChannel("vaultnotes_alarms");
        }
        boolean de = isSystemGerman();
        String name = de ? "VaultNotes Alarme" : "VaultNotes Alarms";
        String desc = de ? "Dringende, dauerhafte Alarme" : "High-priority persistent alarms";

        NotificationChannel existing = nm.getNotificationChannel(ALARM_CHANNEL_ID);
        if (existing == null) {
            NotificationChannel channel = new NotificationChannel(
                    ALARM_CHANNEL_ID,
                    name,
                    NotificationManager.IMPORTANCE_HIGH
            );
            channel.setDescription(desc);
            Uri alarmUri = resolveAlarmUri();
            if (alarmUri != null) {
                AudioAttributes attrs = new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_ALARM)
                        .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
                        .build();
                channel.setSound(alarmUri, attrs);
            }
            channel.enableVibration(true);
            channel.setVibrationPattern(new long[]{0, 600, 400, 600, 800});
            channel.setLockscreenVisibility(Notification.VISIBILITY_PRIVATE);
            nm.createNotificationChannel(channel);
        } else {
            existing.setName(name);
            existing.setDescription(desc);
            nm.createNotificationChannel(existing);
        }
    }

    private static Uri resolveAlarmUri() {
        int[] types = new int[]{
                RingtoneManager.TYPE_ALARM,
                RingtoneManager.TYPE_RINGTONE,
                RingtoneManager.TYPE_NOTIFICATION
        };
        for (int type : types) {
            Uri uri = RingtoneManager.getDefaultUri(type);
            if (uri != null) {
                return uri;
            }
        }
        return null;
    }

    private static void markAlarmActive(Context context, long taskId) {
        synchronized (STATE_LOCK) {
            SharedPreferences prefs = statePrefs(context);
            List<Long> active = readActiveAlarmIdsLocked(prefs);
            if (!active.contains(taskId)) {
                active.add(taskId);
            }
            JSONArray arr = new JSONArray();
            for (Long id : active) {
                arr.put(id);
            }
            prefs.edit()
                    .putLong(KEY_ACTIVE_ALARM_TASK_ID, taskId)
                    .putString(KEY_ACTIVE_ALARM_IDS, arr.toString())
                    .apply();
        }
    }

    private static void clearAlarmActive(Context context, long taskId) {
        synchronized (STATE_LOCK) {
            SharedPreferences prefs = statePrefs(context);
            List<Long> active = readActiveAlarmIdsLocked(prefs);
            active.remove(taskId);
            JSONArray arr = new JSONArray();
            for (Long id : active) {
                arr.put(id);
            }
            long currentPrimary = prefs.getLong(KEY_ACTIVE_ALARM_TASK_ID, Long.MIN_VALUE);
            long nextPrimary = currentPrimary;
            if (currentPrimary == taskId) {
                nextPrimary = active.isEmpty() ? Long.MIN_VALUE : active.get(active.size() - 1);
            }
            prefs.edit()
                    .putLong(KEY_ACTIVE_ALARM_TASK_ID, nextPrimary)
                    .putString(KEY_ACTIVE_ALARM_IDS, arr.toString())
                    .apply();
        }
    }

    private static boolean isAlarmActive(Context context, long taskId) {
        synchronized (STATE_LOCK) {
            return readActiveAlarmIdsLocked(statePrefs(context)).contains(taskId);
        }
    }

    private static long getActiveAlarmTaskId(Context context) {
        synchronized (STATE_LOCK) {
            SharedPreferences prefs = statePrefs(context);
            List<Long> active = readActiveAlarmIdsLocked(prefs);
            if (!active.isEmpty()) {
                return active.get(active.size() - 1);
            }
            long primary = prefs.getLong(KEY_ACTIVE_ALARM_TASK_ID, Long.MIN_VALUE);
            return active.contains(primary) ? primary : Long.MIN_VALUE;
        }
    }

    private static List<Long> readActiveAlarmIdsLocked(SharedPreferences prefs) {
        List<Long> result = new ArrayList<>();
        String raw = prefs.getString(KEY_ACTIVE_ALARM_IDS, "[]");
        try {
            JSONArray arr = new JSONArray(raw);
            for (int i = 0; i < arr.length(); i++) {
                long id = arr.optLong(i, Long.MIN_VALUE);
                if (id != Long.MIN_VALUE && !result.contains(id)) {
                    result.add(id);
                }
            }
        } catch (Exception ignored) {
        }
        return result;
    }

    private static boolean isLeapYear(int year) {
        return (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
    }

    private static int daysInMonth(int year, int month) {
        switch (month) {
            case 1:
            case 3:
            case 5:
            case 7:
            case 8:
            case 10:
            case 12:
                return 31;
            case 4:
            case 6:
            case 9:
            case 11:
                return 30;
            case 2:
                return isLeapYear(year) ? 29 : 28;
            default:
                return 30;
        }
    }

    /** Wochentag mit Montag = 0 .. Sonntag = 6 (identisch zu rust/src/calendar.rs). */
    private static int weekdayMon0(int year, int month, int day) {
        final int[] t = {0, 3, 2, 5, 0, 3, 5, 1, 4, 6, 2, 4};
        int m = Math.max(1, Math.min(12, month));
        int y = m < 3 ? year - 1 : year;
        int sun0 = Math.floorMod(y + Math.floorDiv(y, 4) - Math.floorDiv(y, 100)
                + Math.floorDiv(y, 400) + t[m - 1] + day, 7);
        return Math.floorMod(sun0 + 6, 7);
    }

    private static int[] addDays(int year, int month, int day, int deltaDays) {
        int y = year;
        int m = month;
        int d = day + deltaDays;
        while (d > daysInMonth(y, m)) {
            d -= daysInMonth(y, m);
            m++;
            if (m > 12) {
                m = 1;
                y++;
            }
        }
        while (d < 1) {
            m--;
            if (m < 1) {
                m = 12;
                y--;
            }
            d += daysInMonth(y, m);
        }
        return new int[]{y, m, d};
    }

    public static int[] alignDateToRecurDays(int year, int month, int day, int recurDays) {
        int mask = recurDays & ALL_WEEKDAYS_MASK;
        if (mask == 0) return null;
        if ((mask & (1 << weekdayMon0(year, month, day))) != 0) {
            return new int[]{year, month, day};
        }
        return nextOccurrenceDate(year, month, day, RECURRENCE_DAYS, mask);
    }

    private static int[] nextOccurrenceDate(int year, int month, int day, int recurrence, int recurDays) {
        switch (recurrence) {
            case RECURRENCE_DAILY:
                return addDays(year, month, day, 1);
            case RECURRENCE_WEEKLY:
                return addDays(year, month, day, 7);
            case RECURRENCE_MONTHLY: {
                int ty = month == 12 ? year + 1 : year;
                int tm = month == 12 ? 1 : month + 1;
                int td = Math.min(day, daysInMonth(ty, tm));
                return new int[]{ty, tm, td};
            }
            case RECURRENCE_DAYS: {
                int mask = recurDays & ALL_WEEKDAYS_MASK;
                if (mask == 0) return null;
                int[] cur = new int[]{year, month, day};
                for (int i = 0; i < 7; i++) {
                    cur = addDays(cur[0], cur[1], cur[2], 1);
                    if ((mask & (1 << weekdayMon0(cur[0], cur[1], cur[2]))) != 0) {
                        return cur;
                    }
                }
                return null;
            }
            default:
                return null;
        }
    }

    private static long computeEventMillis(int year, int month, int day, int hour, int minute) {
        Calendar cal = Calendar.getInstance();
        cal.set(Calendar.YEAR, year);
        cal.set(Calendar.MONTH, month - 1);
        cal.set(Calendar.DAY_OF_MONTH, day);
        cal.set(Calendar.HOUR_OF_DAY, hour);
        cal.set(Calendar.MINUTE, minute);
        cal.set(Calendar.SECOND, 0);
        cal.set(Calendar.MILLISECOND, 0);
        return cal.getTimeInMillis();
    }

    /**
     * Berechnet das nächste zukünftige Vorkommen (strikt nach `now`) für eine wiederkehrende Aufgabe.
     * Gibt `int[]{year, month, day}` zurück oder `null`, falls keine gültige Wiederholung existiert.
     */
    private static int[] advanceRecurringUntilFuture(
            int year,
            int month,
            int day,
            int hour,
            int minute,
            int leadMinutes,
            int recurrence,
            int recurDays,
            long now,
            boolean mustAdvanceAtLeastOnce
    ) {
        if (recurrence == RECURRENCE_NONE) return null;
        int safeLead = Math.max(0, leadMinutes);
        int[] cur = new int[]{year, month, day};
        if (mustAdvanceAtLeastOnce) {
            cur = nextOccurrenceDate(cur[0], cur[1], cur[2], recurrence, recurDays);
            if (cur == null) return null;
        }
        for (int step = 0; step < 500; step++) {
            long eventMillis = computeEventMillis(cur[0], cur[1], cur[2], hour, minute);
            long triggerMillis = eventMillis - (safeLead * 60_000L);
            if (eventMillis > now && triggerMillis > now) {
                return cur;
            }
            cur = nextOccurrenceDate(cur[0], cur[1], cur[2], recurrence, recurDays);
            if (cur == null) return null;
        }
        return null;
    }

    private static String formatLeadDuration(int leadMin, boolean isDe) {
        if (leadMin >= 1440 && leadMin % 1440 == 0) {
            int days = leadMin / 1440;
            if (isDe) {
                return days == 1 ? "1 Tag" : (days + " Tagen");
            }
            return days == 1 ? "1 day" : (days + " days");
        }
        if (leadMin >= 60 && leadMin % 60 == 0) {
            int hours = leadMin / 60;
            if (isDe) {
                return hours == 1 ? "1 Std." : (hours + " Std.");
            }
            return hours == 1 ? "1 hr" : (hours + " hrs");
        }
        return isDe ? (leadMin + " Min.") : (leadMin + " min");
    }

    public static void saveScheduledAlarm(
            Context context,
            long taskId,
            String title,
            int year,
            int month,
            int day,
            int hour,
            int minute,
            int leadMinutes,
            boolean isDe,
            boolean isAlarm,
            boolean hasWallClock,
            long triggerMillis,
            long eventMillis,
            int recurrence,
            int recurDays
    ) {
        saveScheduledReminder(
                context,
                REMINDER_KIND_TASK,
                taskId,
                title,
                year,
                month,
                day,
                hour,
                minute,
                leadMinutes,
                isDe,
                isAlarm,
                hasWallClock,
                triggerMillis,
                eventMillis,
                recurrence,
                recurDays,
                false
        );
    }

    public static void saveScheduledEvent(
            Context context,
            long eventId,
            String title,
            int year,
            int month,
            int day,
            int hour,
            int minute,
            int leadMinutes,
            boolean isDe,
            long triggerMillis,
            long eventMillis
    ) {
        saveScheduledReminder(
                context,
                REMINDER_KIND_EVENT,
                eventId,
                title,
                year,
                month,
                day,
                hour,
                minute,
                leadMinutes,
                isDe,
                false,
                true,
                triggerMillis,
                eventMillis,
                RECURRENCE_NONE,
                0,
                false
        );
    }

    private static void saveScheduledReminder(
            Context context,
            int reminderKind,
            long id,
            String title,
            int year,
            int month,
            int day,
            int hour,
            int minute,
            int leadMinutes,
            boolean isDe,
            boolean isAlarm,
            boolean hasWallClock,
            long triggerMillis,
            long eventMillis,
            int recurrence,
            int recurDays,
            boolean snoozeFollowup
    ) {
        if (id < 0) return;
        synchronized (STATE_LOCK) {
            SharedPreferences prefs = statePrefs(context);
            JSONObject map = readScheduledMapLocked(prefs);
            try {
                JSONObject entry = new JSONObject();
                entry.put("reminderKind", reminderKind);
                entry.put(reminderKind == REMINDER_KIND_EVENT ? "eventId" : "taskId", id);
                entry.put("title", title != null ? title : "VaultNotes");
                entry.put("year", year);
                entry.put("month", month);
                entry.put("day", day);
                entry.put("hour", hour);
                entry.put("minute", minute);
                entry.put("leadMinutes", leadMinutes);
                entry.put("isDe", isDe);
                entry.put("isAlarm", reminderKind == REMINDER_KIND_TASK && isAlarm);
                entry.put("hasWallClock", hasWallClock);
                entry.put("triggerMillis", triggerMillis);
                entry.put("eventMillis", eventMillis);
                entry.put("recurrence", reminderKind == REMINDER_KIND_TASK ? recurrence : RECURRENCE_NONE);
                entry.put("recurDays", reminderKind == REMINDER_KIND_TASK ? recurDays : 0);
                if (snoozeFollowup) {
                    entry.put("snoozeFollowup", true);
                }
                map.put(scheduledMirrorKey(reminderKind, id), entry);
                prefs.edit().putString(KEY_SCHEDULED_ALARMS, map.toString()).apply();
            } catch (Exception e) {
                Log.e("VaultNotes", "Failed to persist scheduled reminder mirror kind="
                        + reminderKind + " id=" + id, e);
            }
        }
    }

    private static JSONObject readScheduledAlarmCopy(Context context, long taskId) {
        synchronized (STATE_LOCK) {
            JSONObject map = readScheduledMapLocked(statePrefs(context));
            JSONObject entry = map.optJSONObject(scheduledMirrorKey(REMINDER_KIND_TASK, taskId));
            if (entry == null) return null;
            try {
                return new JSONObject(entry.toString());
            } catch (Exception e) {
                return null;
            }
        }
    }

    /** Liefert alle aktuell im Android-Spiegel gespeicherten `(reminderKind, id)`-Paare. */
    public static List<long[]> getScheduledMirrorEntries(Context context) {
        List<long[]> entries = new ArrayList<>();
        JSONObject snapshot;
        synchronized (STATE_LOCK) {
            snapshot = readScheduledMapLocked(statePrefs(context));
        }
        Iterator<String> keys = snapshot.keys();
        while (keys.hasNext()) {
            String key = keys.next();
            JSONObject entry = snapshot.optJSONObject(key);
            int storedKind = entry != null ? entry.optInt("reminderKind", REMINDER_KIND_TASK) : REMINDER_KIND_TASK;
            int reminderKind = key.startsWith(EVENT_MIRROR_PREFIX) || storedKind == REMINDER_KIND_EVENT
                    ? REMINDER_KIND_EVENT
                    : REMINDER_KIND_TASK;
            long reminderId = entry != null
                    ? entry.optLong(reminderKind == REMINDER_KIND_EVENT ? "eventId" : "taskId", -1L)
                    : -1L;
            if (reminderId < 0) {
                try {
                    String rawId = reminderKind == REMINDER_KIND_EVENT
                            ? key.substring(EVENT_MIRROR_PREFIX.length())
                            : key;
                    reminderId = Long.parseLong(rawId);
                } catch (Exception ignored) {
                }
            }
            if (reminderId >= 0) {
                entries.add(new long[]{reminderKind, reminderId});
            }
        }
        return entries;
    }

    public static void removeScheduledAlarm(Context context, long taskId) {
        removeScheduledReminder(context, REMINDER_KIND_TASK, taskId);
    }

    public static void removeScheduledEvent(Context context, long eventId) {
        removeScheduledReminder(context, REMINDER_KIND_EVENT, eventId);
    }

    private static void removeScheduledReminder(Context context, int reminderKind, long id) {
        synchronized (STATE_LOCK) {
            SharedPreferences prefs = statePrefs(context);
            JSONObject map = readScheduledMapLocked(prefs);
            String key = scheduledMirrorKey(reminderKind, id);
            if (map.has(key)) {
                map.remove(key);
                prefs.edit().putString(KEY_SCHEDULED_ALARMS, map.toString()).apply();
            }
        }
    }

    public static void rescheduleStoredAlarms(Context context) {
        JSONObject snapshot;
        synchronized (STATE_LOCK) {
            snapshot = readScheduledMapLocked(statePrefs(context));
        }
        if (snapshot.length() == 0) {
            return;
        }

        long now = System.currentTimeMillis();
        JSONObject updated = new JSONObject();
        int rescheduledCount = 0;
        int purgedCount = 0;

        Iterator<String> keys = snapshot.keys();
        while (keys.hasNext()) {
            String key = keys.next();
            JSONObject entry = snapshot.optJSONObject(key);
            if (entry == null) {
                purgedCount++;
                continue;
            }
            int storedKind = entry.optInt("reminderKind", REMINDER_KIND_TASK);
            int reminderKind = key.startsWith(EVENT_MIRROR_PREFIX) || storedKind == REMINDER_KIND_EVENT
                    ? REMINDER_KIND_EVENT
                    : REMINDER_KIND_TASK;
            long reminderId = entry.optLong(
                    reminderKind == REMINDER_KIND_EVENT ? "eventId" : "taskId",
                    -1L
            );
            if (reminderId < 0) {
                // Altbestand: Task-Spiegel nutzen weiterhin die reine ID als Schlüssel.
                try {
                    String rawId = reminderKind == REMINDER_KIND_EVENT
                            ? key.substring(EVENT_MIRROR_PREFIX.length())
                            : key;
                    reminderId = Long.parseLong(rawId);
                } catch (Exception ignored) {
                }
            }
            if (reminderId < 0) {
                purgedCount++;
                continue;
            }
            String title = entry.optString("title", "VaultNotes");
            int leadMinutes = Math.max(0, entry.optInt("leadMinutes", 0));
            boolean isDe = entry.optBoolean("isDe", true);
            boolean isAlarm = reminderKind == REMINDER_KIND_TASK
                    && entry.optBoolean("isAlarm", false);
            boolean hasWallClock = entry.optBoolean("hasWallClock", false);
            int recurrence = reminderKind == REMINDER_KIND_TASK
                    ? entry.optInt("recurrence", RECURRENCE_NONE)
                    : RECURRENCE_NONE;
            int recurDays = reminderKind == REMINDER_KIND_TASK
                    ? entry.optInt("recurDays", 0)
                    : 0;

            long triggerMillis;
            long eventMillis;

            if (hasWallClock) {
                int year = entry.optInt("year", 0);
                int month = entry.optInt("month", 1);
                int day = entry.optInt("day", 1);
                int hour = entry.optInt("hour", 0);
                int minute = entry.optInt("minute", 0);

                if (reminderKind == REMINDER_KIND_TASK && recurrence == RECURRENCE_DAYS && (recurDays & ALL_WEEKDAYS_MASK) != 0) {
                    int[] aligned = alignDateToRecurDays(year, month, day, recurDays);
                    if (aligned != null) {
                        year = aligned[0];
                        month = aligned[1];
                        day = aligned[2];
                    }
                }

                eventMillis = computeEventMillis(year, month, day, hour, minute);
                triggerMillis = eventMillis - (leadMinutes * 60_000L);
                if (eventMillis <= now || triggerMillis <= now) {
                    if (reminderKind == REMINDER_KIND_TASK && recurrence != RECURRENCE_NONE) {
                        int[] nextDate = advanceRecurringUntilFuture(
                                year, month, day, hour, minute, leadMinutes,
                                recurrence, recurDays, now, false
                        );
                        if (nextDate == null) {
                            purgedCount++;
                            continue;
                        }
                        year = nextDate[0];
                        month = nextDate[1];
                        day = nextDate[2];
                        eventMillis = computeEventMillis(year, month, day, hour, minute);
                        triggerMillis = eventMillis - (leadMinutes * 60_000L);
                    } else {
                        purgedCount++;
                        continue;
                    }
                }
                try {
                    entry.put("year", year);
                    entry.put("month", month);
                    entry.put("day", day);
                } catch (Exception ignored) {
                }
            } else {
                triggerMillis = entry.optLong("triggerMillis", 0L);
                eventMillis = entry.optLong("eventMillis", triggerMillis);
                if (triggerMillis <= now - 5 * 60_000L) {
                    purgedCount++;
                    continue;
                }
                if (triggerMillis <= now) {
                    triggerMillis = now + 3_000L;
                }
            }

            boolean ok;
            if (reminderKind == REMINDER_KIND_EVENT) {
                ok = MainActivity.scheduleEventTrigger(
                        context,
                        triggerMillis,
                        reminderId,
                        title,
                        leadMinutes,
                        isDe
                );
            } else {
                ok = MainActivity.scheduleTrigger(
                        context,
                        triggerMillis,
                        reminderId,
                        title,
                        leadMinutes,
                        isDe,
                        isAlarm
                );
            }
            if (ok) {
                try {
                    entry.put("triggerMillis", triggerMillis);
                    entry.put("eventMillis", eventMillis);
                    updated.put(scheduledMirrorKey(reminderKind, reminderId), entry);
                    rescheduledCount++;
                } catch (Exception ignored) {
                }
            } else {
                purgedCount++;
            }
        }

        synchronized (STATE_LOCK) {
            statePrefs(context).edit().putString(KEY_SCHEDULED_ALARMS, updated.toString()).apply();
        }
        Log.i("VaultNotes", "Rescheduled alarms=" + rescheduledCount + ", purged=" + purgedCount);
    }

    private static JSONObject readScheduledMapLocked(SharedPreferences prefs) {
        String raw = prefs.getString(KEY_SCHEDULED_ALARMS, "{}");
        try {
            return new JSONObject(raw);
        } catch (Exception e) {
            return new JSONObject();
        }
    }

    public static boolean stopAlarm(Context context, long taskId) {
        NotificationManager nm = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        boolean cancelled = true;
        if (nm != null && taskId >= 0) {
            nm.cancel(scopedId(KIND_ALARM_NOTIF, taskId));
        } else if (nm != null) {
            cancelled = cancelOwnedNotification(nm, scopedId(KIND_ALARM_NOTIF, taskId),
                    buildAlarmContentIntent(context, taskId,
                            PendingIntent.FLAG_NO_CREATE | PendingIntent.FLAG_IMMUTABLE));
        } else {
            cancelled = false;
        }
        clearAlarmActive(context, taskId);
        Intent stopped = new Intent(ACTION_ALARM_STOPPED);
        stopped.setPackage(context.getPackageName());
        stopped.putExtra(EXTRA_TASK_ID, taskId);
        context.sendBroadcast(stopped);
        return cancelled;
    }

    public static boolean stopAlarmIfMatching(Context context, long taskId) {
        if (taskId < 0 || isAlarmActive(context, taskId)) {
            return stopAlarm(context, taskId);
        }
        return true;
    }

    public static boolean cancelTaskReminderNotification(Context context, long taskId) {
        NotificationManager nm = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm == null) return false;
        int id = scopedId(KIND_REMINDER_NOTIF, taskId);
        if (taskId >= 0) {
            nm.cancel(id);
            return true;
        }
        return cancelOwnedNotification(nm, id,
                buildTaskReminderContentIntent(context, taskId,
                        PendingIntent.FLAG_NO_CREATE | PendingIntent.FLAG_IMMUTABLE));
    }

    public static boolean cancelEventReminderNotification(Context context, long eventId) {
        NotificationManager nm = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm == null) return false;
        int id = eventScopedId(KIND_REMINDER_NOTIF, eventId);
        if (eventId >= 0) {
            nm.cancel(id);
            return true;
        }
        return cancelOwnedNotification(nm, id,
                buildEventReminderContentIntent(context, eventId,
                        PendingIntent.FLAG_NO_CREATE | PendingIntent.FLAG_IMMUTABLE));
    }

    private static boolean cancelOwnedNotification(
            NotificationManager nm,
            int notificationId,
            PendingIntent expectedContentIntent
    ) {
        try {
            boolean found = false;
            for (StatusBarNotification active : nm.getActiveNotifications()) {
                if (active.getId() != notificationId) continue;
                found = true;
                Notification notification = active.getNotification();
                PendingIntent actual = notification != null ? notification.contentIntent : null;
                if (expectedContentIntent == null || actual == null
                        || !actual.equals(expectedContentIntent)) {
                    return false;
                }
                nm.cancel(notificationId);
                return true;
            }
            return !found || expectedContentIntent == null;
        } catch (Exception e) {
            Log.e("VaultNotes", "Failed to inspect active notification id=" + notificationId, e);
            return false;
        }
    }

    private static PendingIntent buildTaskReminderContentIntent(Context context, long taskId, int flags) {
        Intent launchIntent = new Intent(context, MainActivity.class);
        launchIntent.setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        launchIntent.setData(Uri.parse("vaultnotes://task/" + taskId));
        launchIntent.putExtra(EXTRA_TASK_ID, taskId);
        return PendingIntent.getActivity(context, scopedId(KIND_REMINDER_NOTIF, taskId), launchIntent, flags);
    }

    private static PendingIntent buildEventReminderContentIntent(Context context, long eventId, int flags) {
        Intent launchIntent = new Intent(context, MainActivity.class);
        launchIntent.setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        launchIntent.setData(Uri.parse("vaultnotes://event/" + eventId));
        launchIntent.putExtra(EXTRA_REMINDER_KIND, REMINDER_KIND_EVENT);
        launchIntent.putExtra(EXTRA_EVENT_ID, eventId);
        return PendingIntent.getActivity(context, eventScopedId(KIND_REMINDER_NOTIF, eventId), launchIntent, flags);
    }

    private static PendingIntent buildAlarmContentIntent(Context context, long taskId, int flags) {
        Intent activityIntent = new Intent(context, AlarmActivity.class);
        activityIntent.setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        activityIntent.setData(Uri.parse("vaultnotes://alarm/" + taskId));
        activityIntent.putExtra(EXTRA_TASK_ID, taskId);
        return PendingIntent.getActivity(context, scopedId(KIND_ALARM_NOTIF, taskId), activityIntent, flags);
    }

    private static Notification buildPublicVersionNotification(Context context, String channelId, boolean isDe, boolean isAlarm) {
        String title = isDe ? "VaultNotes Erinnerung" : "VaultNotes Reminder";
        String body = isDe ? "Entsperren, um Details anzuzeigen" : "Unlock to view details";
        return new Notification.Builder(context, channelId)
                .setSmallIcon(R.drawable.ic_stat_vaultnotes)
                .setColor(BRAND_COLOR)
                .setContentTitle(title)
                .setContentText(body)
                .setCategory(isAlarm ? Notification.CATEGORY_ALARM : Notification.CATEGORY_REMINDER)
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .build();
    }

    @Override
    public void onReceive(Context context, Intent intent) {
        PowerManager.WakeLock wakeLock = null;
        try {
            PowerManager pm = (PowerManager) context.getSystemService(Context.POWER_SERVICE);
            if (pm != null) {
                wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "VaultNotes:ReminderWakeLock");
                wakeLock.setReferenceCounted(false);
                wakeLock.acquire(5_000L);
            }

            handleIntent(context, intent);
        } finally {
            if (wakeLock != null && wakeLock.isHeld()) {
                try {
                    wakeLock.release();
                } catch (Exception ignored) {
                }
            }
        }
    }

    private void handleIntent(Context context, Intent intent) {
        String action = intent != null ? intent.getAction() : null;

        if (ACTION_ALARM_STOP.equals(action)) {
            if (intent != null && intent.hasExtra(EXTRA_TASK_ID)) {
                long reqTaskId = intent.getLongExtra(EXTRA_TASK_ID, Long.MIN_VALUE);
                if (reqTaskId < 0 || isAlarmActive(context, reqTaskId)) {
                    stopAlarm(context, reqTaskId);
                    Log.i("VaultNotes", "Stopped persistent alarm for task=" + reqTaskId);
                } else {
                    Log.w("VaultNotes", "Ignored ACTION_ALARM_STOP for inactive/mismatched task=" + reqTaskId);
                }
            } else {
                long activeId = getActiveAlarmTaskId(context);
                if (activeId != Long.MIN_VALUE) {
                    stopAlarm(context, activeId);
                    Log.i("VaultNotes", "Stopped active persistent alarm task=" + activeId);
                }
            }
            return;
        }

        int reminderKind = intent != null
                ? intent.getIntExtra(EXTRA_REMINDER_KIND, REMINDER_KIND_TASK)
                : REMINDER_KIND_TASK;
        if (reminderKind == REMINDER_KIND_EVENT) {
            long eventId = intent != null ? intent.getLongExtra(EXTRA_EVENT_ID, -1L) : -1L;
            if (eventId < 0) return;
            String eventTitleRaw = intent.getStringExtra(EXTRA_TITLE);
            String eventTitle = (eventTitleRaw == null || eventTitleRaw.trim().isEmpty())
                    ? "VaultNotes"
                    : eventTitleRaw;
            int eventLeadMin = Math.max(0, intent.getIntExtra(EXTRA_LEAD_MIN, 0));
            boolean eventIsDe = intent.getBooleanExtra(EXTRA_IS_DE, true);
            removeScheduledEvent(context, eventId);
            postEventReminder(context, eventId, eventTitle, eventLeadMin, eventIsDe);
            return;
        }

        long taskId = intent != null ? intent.getLongExtra(EXTRA_TASK_ID, 0L) : 0L;
        String titleRaw = intent != null ? intent.getStringExtra(EXTRA_TITLE) : null;
        String title = (titleRaw == null || titleRaw.trim().isEmpty()) ? "VaultNotes" : titleRaw;
        int leadMin = intent != null ? intent.getIntExtra(EXTRA_LEAD_MIN, 0) : 0;
        boolean isDe = intent == null || intent.getBooleanExtra(EXTRA_IS_DE, true);

        if (ACTION_ALARM_SNOOZE.equals(action)) {
            JSONObject existing = readScheduledAlarmCopy(context, taskId);
            boolean hasRecurringFollowup = existing != null
                    && existing.optInt("recurrence", RECURRENCE_NONE) != RECURRENCE_NONE
                    && existing.optInt("year", 0) > 0;
            int followYear = hasRecurringFollowup ? existing.optInt("year", 0) : 0;
            int followMonth = hasRecurringFollowup ? existing.optInt("month", 1) : 1;
            int followDay = hasRecurringFollowup ? existing.optInt("day", 1) : 1;
            int followHour = hasRecurringFollowup ? existing.optInt("hour", 0) : 0;
            int followMinute = hasRecurringFollowup ? existing.optInt("minute", 0) : 0;
            int followLead = hasRecurringFollowup ? Math.max(0, existing.optInt("leadMinutes", 0)) : 0;
            int followRecurrence = hasRecurringFollowup ? existing.optInt("recurrence", RECURRENCE_NONE) : RECURRENCE_NONE;
            int followRecurDays = hasRecurringFollowup ? existing.optInt("recurDays", 0) : 0;

            stopAlarm(context, taskId);
            long triggerMillis = System.currentTimeMillis() + 5 * 60_000L;
            saveScheduledReminder(
                    context,
                    REMINDER_KIND_TASK,
                    taskId,
                    title,
                    followYear, followMonth, followDay, followHour, followMinute,
                    followLead,
                    isDe,
                    true,
                    false,
                    triggerMillis,
                    triggerMillis,
                    followRecurrence,
                    followRecurDays,
                    hasRecurringFollowup
            );
            MainActivity.scheduleTrigger(context, triggerMillis, taskId, title, 0, isDe, true);
            Log.i("VaultNotes", "Snoozed persistent alarm for 5 min task=" + taskId);
            return;
        }

        boolean isAlarm = intent != null && intent.getBooleanExtra(EXTRA_IS_ALARM, false);

        // Bei wiederkehrenden Aufgaben sofort die nächste zukünftige Instanz nachplanen,
        // ansonsten den Spiegel-Eintrag entfernen.
        JSONObject storedBeforeFire = readScheduledAlarmCopy(context, taskId);
        removeScheduledAlarm(context, taskId);
        if (storedBeforeFire != null) {
            int storedRecurrence = storedBeforeFire.optInt("recurrence", RECURRENCE_NONE);
            int storedRecurDays = storedBeforeFire.optInt("recurDays", 0);
            boolean storedHasWallClock = storedBeforeFire.optBoolean("hasWallClock", false);
            boolean isSnoozeFollowup = storedBeforeFire.optBoolean("snoozeFollowup", false);
            if (storedRecurrence != RECURRENCE_NONE && (storedHasWallClock || isSnoozeFollowup)) {
                int sYear = storedBeforeFire.optInt("year", 0);
                int sMonth = storedBeforeFire.optInt("month", 1);
                int sDay = storedBeforeFire.optInt("day", 1);
                int sHour = storedBeforeFire.optInt("hour", 0);
                int sMinute = storedBeforeFire.optInt("minute", 0);
                int sLead = Math.max(0, storedBeforeFire.optInt("leadMinutes", leadMin));
                boolean sAlarm = storedBeforeFire.optBoolean("isAlarm", isAlarm);
                long now = System.currentTimeMillis();
                int[] nextDate = advanceRecurringUntilFuture(
                        sYear, sMonth, sDay, sHour, sMinute, sLead,
                        storedRecurrence, storedRecurDays, now, storedHasWallClock
                );
                if (nextDate != null) {
                    long nextEventMillis = computeEventMillis(nextDate[0], nextDate[1], nextDate[2], sHour, sMinute);
                    long nextTriggerMillis = nextEventMillis - (sLead * 60_000L);
                    boolean nextOk = MainActivity.scheduleTrigger(
                            context,
                            nextTriggerMillis,
                            taskId,
                            title,
                            sLead,
                            isDe,
                            sAlarm
                    );
                    if (nextOk) {
                        saveScheduledAlarm(
                                context,
                                taskId,
                                title,
                                nextDate[0],
                                nextDate[1],
                                nextDate[2],
                                sHour,
                                sMinute,
                                sLead,
                                isDe,
                                sAlarm,
                                true,
                                nextTriggerMillis,
                                nextEventMillis,
                                storedRecurrence,
                                storedRecurDays
                        );
                    }
                }
            }
        }

        if (isAlarm) {
            postPersistentAlarm(context, taskId, title, leadMin, isDe);
            return;
        }

        ensureChannel(context);

        String header;
        String body;
        if (isDe) {
            if (leadMin > 0) {
                String dur = formatLeadDuration(leadMin, true);
                header = "Erinnerung · In " + dur;
                body = "In " + dur + " ist: " + title;
            } else {
                header = "Termin jetzt";
                body = title;
            }
        } else {
            if (leadMin > 0) {
                String dur = formatLeadDuration(leadMin, false);
                header = "Reminder · In " + dur;
                body = "In " + dur + ": " + title;
            } else {
                header = "Due now";
                body = title;
            }
        }

        int reminderId = scopedId(KIND_REMINDER_NOTIF, taskId);

        PendingIntent contentIntent = buildTaskReminderContentIntent(
                context, taskId,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE
        );

        Notification publicVersion = buildPublicVersionNotification(context, CHANNEL_ID, isDe, false);
        Notification notification = new Notification.Builder(context, CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_stat_vaultnotes)
                .setColor(BRAND_COLOR)
                .setContentTitle(header)
                .setContentText(body)
                .setStyle(new Notification.BigTextStyle().bigText(body))
                .setCategory(Notification.CATEGORY_REMINDER)
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .setPublicVersion(publicVersion)
                .setContentIntent(contentIntent)
                .setAutoCancel(true)
                .build();

        NotificationManager nm = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            nm.notify(reminderId, notification);
            Log.i("VaultNotes", "Posted reminder notification id=" + reminderId + " task=" + taskId);
        }
    }

    private void postEventReminder(Context context, long eventId, String title, int leadMin, boolean isDe) {
        ensureChannel(context);

        String header;
        String body;
        if (isDe) {
            if (leadMin > 0) {
                String dur = formatLeadDuration(leadMin, true);
                header = "Termin · In " + dur;
                body = "In " + dur + ": " + title;
            } else {
                header = "Termin jetzt";
                body = title;
            }
        } else {
            if (leadMin > 0) {
                String dur = formatLeadDuration(leadMin, false);
                header = "Appointment · In " + dur;
                body = "In " + dur + ": " + title;
            } else {
                header = "Appointment now";
                body = title;
            }
        }

        int reminderId = eventScopedId(KIND_REMINDER_NOTIF, eventId);
        PendingIntent contentIntent = buildEventReminderContentIntent(
                context, eventId,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE
        );

        Notification publicVersion = buildPublicVersionNotification(context, CHANNEL_ID, isDe, false);
        Notification notification = new Notification.Builder(context, CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_stat_vaultnotes)
                .setColor(BRAND_COLOR)
                .setContentTitle(header)
                .setContentText(body)
                .setStyle(new Notification.BigTextStyle().bigText(body))
                .setCategory(Notification.CATEGORY_REMINDER)
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .setPublicVersion(publicVersion)
                .setContentIntent(contentIntent)
                .setAutoCancel(true)
                .build();

        NotificationManager nm = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            nm.notify(reminderId, notification);
            Log.i("VaultNotes", "Posted event reminder notification id=" + reminderId + " event=" + eventId);
        }
    }

    private void postPersistentAlarm(Context context, long taskId, String title, int leadMin, boolean isDe) {
        ensureAlarmChannel(context);
        markAlarmActive(context, taskId);

        String header = isDe ? "⏰ Wichtiger Alarm" : "⏰ High-Priority Alarm";
        String body;
        if (leadMin > 0) {
            String dur = formatLeadDuration(leadMin, isDe);
            body = "In " + dur + ": " + title;
        } else {
            body = title;
        }

        int alarmNotifId = scopedId(KIND_ALARM_NOTIF, taskId);
        int stopReqId = scopedId(KIND_ALARM_STOP, taskId);
        int snoozeReqId = scopedId(KIND_ALARM_SNOOZE, taskId);

        Intent activityIntent = new Intent(context, AlarmActivity.class);
        activityIntent.setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        activityIntent.setData(Uri.parse("vaultnotes://alarm/" + taskId));
        activityIntent.putExtra(EXTRA_TASK_ID, taskId);
        activityIntent.putExtra(EXTRA_TITLE, title);
        activityIntent.putExtra(EXTRA_LEAD_MIN, leadMin);
        activityIntent.putExtra(EXTRA_IS_DE, isDe);
        PendingIntent activityPi = PendingIntent.getActivity(
                context,
                alarmNotifId,
                activityIntent,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE
        );

        Intent stopIntent = new Intent(context, ReminderReceiver.class);
        stopIntent.setAction(ACTION_ALARM_STOP);
        stopIntent.setData(Uri.parse("vaultnotes://alarm-stop/" + taskId));
        stopIntent.putExtra(EXTRA_TASK_ID, taskId);
        PendingIntent stopPi = PendingIntent.getBroadcast(
                context,
                stopReqId,
                stopIntent,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE
        );

        Intent snoozeIntent = new Intent(context, ReminderReceiver.class);
        snoozeIntent.setAction(ACTION_ALARM_SNOOZE);
        snoozeIntent.setData(Uri.parse("vaultnotes://alarm-snooze/" + taskId));
        snoozeIntent.putExtra(EXTRA_TASK_ID, taskId);
        snoozeIntent.putExtra(EXTRA_TITLE, title);
        snoozeIntent.putExtra(EXTRA_IS_DE, isDe);
        PendingIntent snoozePi = PendingIntent.getBroadcast(
                context,
                snoozeReqId,
                snoozeIntent,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE
        );

        Icon actionIcon = Icon.createWithResource(context, R.drawable.ic_stat_vaultnotes);
        Notification.Action stopAction = new Notification.Action.Builder(
                actionIcon,
                isDe ? "Beenden" : "Stop",
                stopPi
        ).build();
        Notification.Action snoozeAction = new Notification.Action.Builder(
                actionIcon,
                isDe ? "+5 Min" : "+5 min",
                snoozePi
        ).build();

        Notification publicVersion = buildPublicVersionNotification(context, ALARM_CHANNEL_ID, isDe, true);
        Notification notification = new Notification.Builder(context, ALARM_CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_stat_vaultnotes)
                .setColor(BRAND_COLOR)
                .setContentTitle(header)
                .setContentText(body)
                .setStyle(new Notification.BigTextStyle().bigText(body))
                .setCategory(Notification.CATEGORY_ALARM)
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .setPublicVersion(publicVersion)
                .setOngoing(true)
                .setAutoCancel(false)
                .setContentIntent(activityPi)
                .setFullScreenIntent(activityPi, true)
                .addAction(stopAction)
                .addAction(snoozeAction)
                .build();
        notification.flags |= Notification.FLAG_INSISTENT | Notification.FLAG_NO_CLEAR;

        NotificationManager nm = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            nm.notify(alarmNotifId, notification);
            Log.i("VaultNotes", "Posted persistent alarm notification id=" + alarmNotifId + " task=" + taskId);
        }
    }
}
