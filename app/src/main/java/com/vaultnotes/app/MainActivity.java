package com.vaultnotes.app;

import android.Manifest;
import android.annotation.TargetApi;
import android.app.AlarmManager;
import android.app.AlertDialog;
import android.app.NativeActivity;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.Insets;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.provider.Settings;
import android.util.Log;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.nio.charset.StandardCharsets;
import java.util.Calendar;
import java.util.HashSet;
import java.util.List;
import java.util.Locale;
import java.util.Set;

public class MainActivity extends NativeActivity {
    private static final int REQ_POST_NOTIFICATIONS = 1001;
    private static final int REQ_EXPORT_DOCUMENT = 2001;
    private static final int REQ_IMPORT_DOCUMENT = 2002;

    private static final String ACTION_NEW_NOTE = "com.vaultnotes.app.ACTION_NEW_NOTE";
    private static final String ACTION_NEW_TASK = "com.vaultnotes.app.ACTION_NEW_TASK";

    private static final String UI_PREFS_NAME = "vaultnotes_ui_prefs";
    private static final String KEY_NOTIF_PERM_ASKED = "notif_perm_asked";

    private static final int MAX_SAF_IMPORT_BYTES = 32 * 1024 * 1024;

    private volatile int cachedTopDp = 24;
    private volatile int cachedBottomDp = 0;
    private volatile int cachedImeDp = 0;

    private final Object pendingLock = new Object();
    private String pendingSharedText = null;
    private long pendingOpenTaskId = -1L;
    private long pendingOpenEventId = -1L;
    private String pendingAction = null;

    private final Object safLock = new Object();
    private String pendingExportContent = null;
    private int safExportStatus = 0; // 0 = idle/pending, 1 = ok, -1 = cancelled, -2 = error
    private String safImportResult = null;
    private int safImportStatus = 0; // 0 = idle/pending, 1 = ready, -1 = cancelled, -2 = error

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        applyEdgeToEdge();
        attachInsetsListener();

        ReminderReceiver.ensureChannel(this);
        ReminderReceiver.ensureAlarmChannel(this);

        handleIncomingIntent(getIntent());
        maybeRequestNotificationPermissionOnStart();
    }

    @Override
    public void onAttachedToWindow() {
        super.onAttachedToWindow();
        View decor = getWindow() != null ? getWindow().getDecorView() : null;
        if (decor != null) {
            WindowInsets rootInsets = decor.getRootWindowInsets();
            if (rootInsets != null) {
                updateInsetsFromWindowInsets(rootInsets);
            }
            decor.requestApplyInsets();
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        handleIncomingIntent(intent);
    }

    @Override
    protected void onResume() {
        super.onResume();
        View decor = getWindow() != null ? getWindow().getDecorView() : null;
        if (decor != null) {
            decor.requestApplyInsets();
        }
    }

    @SuppressWarnings("deprecation")
    private void applyEdgeToEdge() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
            WindowManager.LayoutParams lp = getWindow().getAttributes();
            lp.layoutInDisplayCutoutMode = Build.VERSION.SDK_INT >= Build.VERSION_CODES.R
                    ? WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_ALWAYS
                    : WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            getWindow().setAttributes(lp);
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Api30WindowHelper.configureEdgeToEdge(getWindow());
        } else {
            getWindow().getDecorView().setSystemUiVisibility(
                    View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                            | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                            | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
            );
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            getWindow().setNavigationBarContrastEnforced(false);
        }
        if (Build.VERSION.SDK_INT < 35) {
            getWindow().setStatusBarColor(Color.TRANSPARENT);
            getWindow().setNavigationBarColor(Color.TRANSPARENT);
        }
    }

    private void attachInsetsListener() {
        View decor = getWindow().getDecorView();
        decor.setOnApplyWindowInsetsListener((v, insets) -> {
            updateInsetsFromWindowInsets(insets);
            return v.onApplyWindowInsets(insets);
        });
        decor.requestApplyInsets();
    }

    private void updateInsetsFromWindowInsets(WindowInsets insets) {
        if (insets == null) return;
        float density = getSafeDensity();

        int topPx;
        int bottomPx;
        int imePx;

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            int[] px = Api30WindowHelper.getSystemAndImeInsetsPx(insets);
            topPx = px[0];
            bottomPx = px[1];
            imePx = px[2];
        } else {
            @SuppressWarnings("deprecation")
            int sysTop = insets.getSystemWindowInsetTop();
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && insets.getDisplayCutout() != null) {
                sysTop = Math.max(sysTop, insets.getDisplayCutout().getSafeInsetTop());
            }
            @SuppressWarnings("deprecation")
            int stableBottom = insets.getStableInsetBottom();
            @SuppressWarnings("deprecation")
            int sysBottom = insets.getSystemWindowInsetBottom();

            topPx = sysTop;
            bottomPx = stableBottom > 0 ? Math.min(stableBottom, sysBottom) : sysBottom;
            int imeThresholdPx = Math.round(80f * density);
            imePx = (sysBottom - bottomPx > imeThresholdPx) ? sysBottom : 0;
        }

        cachedTopDp = topPx > 0 ? (int) Math.ceil(topPx / density) : 0;
        cachedBottomDp = bottomPx > 0 ? (int) Math.ceil(bottomPx / density) : 0;
        cachedImeDp = imePx > 0 ? (int) Math.ceil(imePx / density) : 0;
    }

    private float getSafeDensity() {
        float density = getResources().getDisplayMetrics().density;
        return density > 0f ? density : 1f;
    }

    public int[] getSystemInsetsDp() {
        return new int[]{cachedTopDp, cachedBottomDp, cachedImeDp};
    }

    /** ISO-639-1 language code of the system locale, used for first-run UI language. */
    public String getSystemLanguage() {
        return Locale.getDefault().getLanguage();
    }

    private void maybeRequestNotificationPermissionOnStart() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            return;
        }
        if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) {
            return;
        }
        SharedPreferences prefs = getSharedPreferences(UI_PREFS_NAME, Context.MODE_PRIVATE);
        boolean askedBefore = prefs.getBoolean(KEY_NOTIF_PERM_ASKED, false);
        if (!askedBefore) {
            prefs.edit().putBoolean(KEY_NOTIF_PERM_ASKED, true).apply();
            requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, REQ_POST_NOTIFICATIONS);
        }
    }

    public boolean hasNotificationPermission() {
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null && !nm.areNotificationsEnabled()) {
            return false;
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            return checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED;
        }
        return true;
    }

    public boolean requestNotificationPermission() {
        if (hasNotificationPermission()) {
            return true;
        }
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            openNotificationSettings();
            return false;
        }
        if (checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED) {
            // Granted at runtime, but disabled at channel/app level in system settings.
            openNotificationSettings();
            return false;
        }

        runOnUiThread(() -> {
            if (isFinishing() || isDestroyed()) return;
            SharedPreferences prefs = getSharedPreferences(UI_PREFS_NAME, Context.MODE_PRIVATE);
            boolean askedBefore = prefs.getBoolean(KEY_NOTIF_PERM_ASKED, false);

            if (shouldShowRequestPermissionRationale(Manifest.permission.POST_NOTIFICATIONS)) {
                boolean isDe = "de".equalsIgnoreCase(Locale.getDefault().getLanguage());
                new AlertDialog.Builder(this)
                        .setTitle(isDe ? "Benachrichtigungen erlauben" : "Allow Notifications")
                        .setMessage(isDe
                                ? "VaultNotes benötigt die Benachrichtigungs-Berechtigung, um dich zuverlässig an Aufgaben und Alarme zu erinnern."
                                : "VaultNotes needs notification permission to reliably deliver task reminders and alarms.")
                        .setPositiveButton(isDe ? "Erlauben" : "Allow", (d, w) -> {
                            prefs.edit().putBoolean(KEY_NOTIF_PERM_ASKED, true).apply();
                            requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, REQ_POST_NOTIFICATIONS);
                        })
                        .setNeutralButton(isDe ? "Einstellungen" : "Settings", (d, w) -> openNotificationSettings())
                        .setNegativeButton(isDe ? "Später" : "Later", null)
                        .show();
            } else if (!askedBefore) {
                prefs.edit().putBoolean(KEY_NOTIF_PERM_ASKED, true).apply();
                requestPermissions(new String[]{Manifest.permission.POST_NOTIFICATIONS}, REQ_POST_NOTIFICATIONS);
            } else {
                openNotificationSettings();
            }
        });
        return false;
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode == REQ_POST_NOTIFICATIONS) {
            boolean granted = grantResults != null
                    && grantResults.length > 0
                    && grantResults[0] == PackageManager.PERMISSION_GRANTED;
            Log.i("VaultNotes", "POST_NOTIFICATIONS permission result granted=" + granted);
            if (granted) {
                ReminderReceiver.ensureChannel(this);
                ReminderReceiver.ensureAlarmChannel(this);
            }
        }
    }

    public boolean canScheduleExactAlarms() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            AlarmManager am = (AlarmManager) getSystemService(Context.ALARM_SERVICE);
            return am != null && am.canScheduleExactAlarms();
        }
        return true;
    }

    public boolean canUseFullScreenIntent() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
            return nm != null && nm.canUseFullScreenIntent();
        }
        return true;
    }

    public void openNotificationSettings() {
        runOnUiThread(() -> {
            Intent intent = new Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS);
            intent.putExtra(Settings.EXTRA_APP_PACKAGE, getPackageName());
            safeStartSettingsIntent(intent);
        });
    }

    public void openExactAlarmSettings() {
        runOnUiThread(() -> {
            Intent intent;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                intent = new Intent(
                        Settings.ACTION_REQUEST_SCHEDULE_EXACT_ALARM,
                        Uri.fromParts("package", getPackageName(), null)
                );
            } else {
                intent = new Intent(
                        Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                        Uri.fromParts("package", getPackageName(), null)
                );
            }
            safeStartSettingsIntent(intent);
        });
    }

    public void openFullscreenIntentSettings() {
        runOnUiThread(() -> {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                Intent intent = new Intent(
                        Settings.ACTION_MANAGE_APP_USE_FULL_SCREEN_INTENT,
                        Uri.fromParts("package", getPackageName(), null)
                );
                safeStartSettingsIntent(intent);
            } else {
                openNotificationSettings();
            }
        });
    }

    private void safeStartSettingsIntent(Intent intent) {
        try {
            startActivity(intent);
        } catch (Exception e) {
            Log.w("VaultNotes", "Falling back to app details settings", e);
            try {
                Intent fallback = new Intent(
                        Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                        Uri.fromParts("package", getPackageName(), null)
                );
                startActivity(fallback);
            } catch (Exception ignored) {
            }
        }
    }

    private void handleIncomingIntent(Intent intent) {
        if (intent == null) return;
        if ((intent.getFlags() & Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0) {
            return;
        }

        int reminderKind = intent.getIntExtra(
                ReminderReceiver.EXTRA_REMINDER_KIND,
                ReminderReceiver.REMINDER_KIND_TASK
        );
        if (reminderKind == ReminderReceiver.REMINDER_KIND_EVENT) {
            long eventId = intent.getLongExtra(ReminderReceiver.EXTRA_EVENT_ID, -1L);
            intent.removeExtra(ReminderReceiver.EXTRA_EVENT_ID);
            intent.removeExtra(ReminderReceiver.EXTRA_REMINDER_KIND);
            if (eventId >= 0) {
                synchronized (pendingLock) {
                    pendingOpenEventId = eventId;
                }
            }
        } else if (intent.hasExtra(ReminderReceiver.EXTRA_TASK_ID)) {
            long taskId = intent.getLongExtra(ReminderReceiver.EXTRA_TASK_ID, -1L);
            intent.removeExtra(ReminderReceiver.EXTRA_TASK_ID);
            if (taskId >= 0) {
                synchronized (pendingLock) {
                    pendingOpenTaskId = taskId;
                }
            }
        }

        String action = intent.getAction();
        if (Intent.ACTION_SEND.equals(action)) {
            String text = intent.getStringExtra(Intent.EXTRA_TEXT);
            String subject = intent.getStringExtra(Intent.EXTRA_SUBJECT);
            intent.removeExtra(Intent.EXTRA_TEXT);
            intent.removeExtra(Intent.EXTRA_SUBJECT);
            intent.setAction(null);

            String combined = null;
            if (text != null && !text.trim().isEmpty()) {
                if (subject != null && !subject.trim().isEmpty() && !text.startsWith(subject.trim())) {
                    combined = "# " + subject.trim() + "\n\n" + text;
                } else {
                    combined = text;
                }
            } else if (subject != null && !subject.trim().isEmpty()) {
                combined = subject.trim();
            }
            if (combined != null) {
                synchronized (pendingLock) {
                    pendingSharedText = combined;
                }
            }
        } else if (ACTION_NEW_NOTE.equals(action)) {
            intent.setAction(null);
            synchronized (pendingLock) {
                pendingAction = "new_note";
            }
        } else if (ACTION_NEW_TASK.equals(action)) {
            intent.setAction(null);
            synchronized (pendingLock) {
                pendingAction = "new_task";
            }
        }
    }

    public String takePendingSharedText() {
        synchronized (pendingLock) {
            String text = pendingSharedText;
            pendingSharedText = null;
            return text;
        }
    }

    public long takePendingOpenTaskId() {
        synchronized (pendingLock) {
            long id = pendingOpenTaskId;
            pendingOpenTaskId = -1L;
            return id;
        }
    }

    public long takePendingOpenEventId() {
        synchronized (pendingLock) {
            long id = pendingOpenEventId;
            pendingOpenEventId = -1L;
            return id;
        }
    }

    public String takePendingAction() {
        synchronized (pendingLock) {
            String action = pendingAction;
            pendingAction = null;
            return action;
        }
    }

    public void shareText(String title, String body) {
        final String safeTitle = title != null ? title.trim() : "";
        final String safeBody = body != null ? body : "";
        runOnUiThread(() -> {
            try {
                Intent sendIntent = new Intent(Intent.ACTION_SEND);
                sendIntent.setType("text/plain");
                if (!safeTitle.isEmpty()) {
                    sendIntent.putExtra(Intent.EXTRA_SUBJECT, safeTitle);
                }
                sendIntent.putExtra(Intent.EXTRA_TEXT, safeBody);
                Intent chooser = Intent.createChooser(
                        sendIntent,
                        safeTitle.isEmpty() ? getString(R.string.app_name) : safeTitle
                );
                startActivity(chooser);
            } catch (Exception e) {
                Log.e("VaultNotes", "Failed to share text", e);
            }
        });
    }

    public boolean startExportDocument(String suggestedName, String content) {
        String fileName = (suggestedName != null && !suggestedName.trim().isEmpty())
                ? suggestedName.trim()
                : "vaultnotes-backup.json";
        String lower = fileName.toLowerCase(Locale.US);
        String mimeType;
        if (lower.endsWith(".md")) {
            mimeType = "text/markdown";
        } else if (lower.endsWith(".txt")) {
            mimeType = "text/plain";
        } else if (lower.endsWith(".json")) {
            mimeType = "application/json";
        } else {
            mimeType = "application/octet-stream";
        }

        synchronized (safLock) {
            pendingExportContent = content != null ? content : "";
            safExportStatus = 0;
        }

        try {
            Intent intent = new Intent(Intent.ACTION_CREATE_DOCUMENT);
            intent.addCategory(Intent.CATEGORY_OPENABLE);
            intent.setType(mimeType);
            intent.putExtra(Intent.EXTRA_TITLE, fileName);
            startActivityForResult(intent, REQ_EXPORT_DOCUMENT);
            return true;
        } catch (Exception e) {
            Log.e("VaultNotes", "Failed to launch SAF export picker", e);
            synchronized (safLock) {
                pendingExportContent = null;
                safExportStatus = -2;
            }
            return false;
        }
    }

    public int pollSafExportStatus() {
        synchronized (safLock) {
            int status = safExportStatus;
            if (status != 0) {
                safExportStatus = 0;
            }
            return status;
        }
    }

    public boolean startImportDocument() {
        synchronized (safLock) {
            safImportResult = null;
            safImportStatus = 0;
        }

        try {
            Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
            intent.addCategory(Intent.CATEGORY_OPENABLE);
            intent.setType("*/*");
            intent.putExtra(Intent.EXTRA_MIME_TYPES, new String[]{
                    "application/json",
                    "text/plain",
                    "text/markdown",
                    "application/octet-stream"
            });
            startActivityForResult(intent, REQ_IMPORT_DOCUMENT);
            return true;
        } catch (Exception e) {
            Log.e("VaultNotes", "Failed to launch SAF import picker", e);
            synchronized (safLock) {
                safImportResult = null;
                safImportStatus = -2;
            }
            return false;
        }
    }

    public String pollSafImportResult() {
        synchronized (safLock) {
            String res = safImportResult;
            if (res != null) {
                safImportResult = null;
                safImportStatus = 0;
            }
            return res;
        }
    }

    public int pollSafImportStatus() {
        synchronized (safLock) {
            int status = safImportStatus;
            if (status == -1 || status == -2) {
                safImportStatus = 0;
            }
            return status;
        }
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);

        if (requestCode == REQ_EXPORT_DOCUMENT) {
            if (resultCode != RESULT_OK || data == null || data.getData() == null) {
                synchronized (safLock) {
                    pendingExportContent = null;
                    safExportStatus = -1;
                }
                return;
            }
            final Uri uri = data.getData();
            final String contentToWrite;
            synchronized (safLock) {
                contentToWrite = pendingExportContent != null ? pendingExportContent : "";
                pendingExportContent = null;
            }
            new Thread(() -> {
                try (OutputStream os = getContentResolver().openOutputStream(uri, "wt")) {
                    if (os == null) {
                        throw new IOException("Null output stream for URI: " + uri);
                    }
                    os.write(contentToWrite.getBytes(StandardCharsets.UTF_8));
                    os.flush();
                    synchronized (safLock) {
                        safExportStatus = 1;
                    }
                } catch (Exception e) {
                    Log.e("VaultNotes", "SAF export write failed", e);
                    synchronized (safLock) {
                        safExportStatus = -2;
                    }
                }
            }, "VaultNotes-SafExport").start();
        } else if (requestCode == REQ_IMPORT_DOCUMENT) {
            if (resultCode != RESULT_OK || data == null || data.getData() == null) {
                synchronized (safLock) {
                    safImportResult = null;
                    safImportStatus = -1;
                }
                return;
            }
            final Uri uri = data.getData();
            new Thread(() -> {
                try (InputStream is = getContentResolver().openInputStream(uri)) {
                    if (is == null) {
                        throw new IOException("Null input stream for URI: " + uri);
                    }
                    ByteArrayOutputStream baos = new ByteArrayOutputStream();
                    byte[] buffer = new byte[8192];
                    int totalBytes = 0;
                    int read;
                    while ((read = is.read(buffer)) != -1) {
                        totalBytes += read;
                        if (totalBytes > MAX_SAF_IMPORT_BYTES) {
                            throw new IOException("Imported file exceeds 32 MB limit");
                        }
                        baos.write(buffer, 0, read);
                    }
                    String text = baos.toString(StandardCharsets.UTF_8.name());
                    synchronized (safLock) {
                        safImportResult = text;
                        safImportStatus = 1;
                    }
                } catch (Exception e) {
                    Log.e("VaultNotes", "SAF import read failed", e);
                    synchronized (safLock) {
                        safImportResult = null;
                        safImportStatus = -2;
                    }
                }
            }, "VaultNotes-SafImport").start();
        }
    }

    /**
     * Returns current local date & time as "YYYY-MM-DD-HH-MM".
     */
    public String getCurrentLocalDateTime() {
        Calendar cal = Calendar.getInstance();
        return String.format(
                Locale.US,
                "%04d-%02d-%02d-%02d-%02d",
                cal.get(Calendar.YEAR),
                cal.get(Calendar.MONTH) + 1,
                cal.get(Calendar.DAY_OF_MONTH),
                cal.get(Calendar.HOUR_OF_DAY),
                cal.get(Calendar.MINUTE)
        );
    }

    /**
     * Schedules an Android AlarmManager reminder (or persistent high-priority alarm)
     * that fires even when the app is closed.
     * Returns true if scheduled, false if the trigger or target time is already in the past.
     */
    public boolean scheduleReminder(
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
            int recurrence,
            int recurDays
    ) {
        try {
            int targetYear = year;
            int targetMonth = month;
            int targetDay = day;
            if (recurrence == ReminderReceiver.RECURRENCE_DAYS && (recurDays & 0x7F) != 0) {
                int[] aligned = ReminderReceiver.alignDateToRecurDays(targetYear, targetMonth, targetDay, recurDays);
                if (aligned != null) {
                    targetYear = aligned[0];
                    targetMonth = aligned[1];
                    targetDay = aligned[2];
                }
            }

            Calendar cal = Calendar.getInstance();
            cal.set(Calendar.YEAR, targetYear);
            cal.set(Calendar.MONTH, targetMonth - 1);
            cal.set(Calendar.DAY_OF_MONTH, targetDay);
            cal.set(Calendar.HOUR_OF_DAY, hour);
            cal.set(Calendar.MINUTE, minute);
            cal.set(Calendar.SECOND, 0);
            cal.set(Calendar.MILLISECOND, 0);

            long eventMillis = cal.getTimeInMillis();
            long now = System.currentTimeMillis();
            int safeLead = Math.max(0, leadMinutes);
            long triggerMillis = eventMillis - (safeLead * 60_000L);

            if (eventMillis <= now || triggerMillis <= now) {
                Log.w("VaultNotes", "Reminder trigger/event time is in the past; skipping schedule for task " + taskId);
                cancelReminderPendingIntents(this, taskId);
                ReminderReceiver.removeScheduledAlarm(this, taskId);
                return false;
            }

            boolean ok = scheduleTrigger(this, triggerMillis, taskId, title, safeLead, isDe, isAlarm);
            if (ok) {
                ReminderReceiver.saveScheduledAlarm(
                        this,
                        taskId,
                        title,
                        targetYear,
                        targetMonth,
                        targetDay,
                        hour,
                        minute,
                        safeLead,
                        isDe,
                        isAlarm,
                        true,
                        triggerMillis,
                        eventMillis,
                        recurrence,
                        recurDays
                );
            }
            return ok;
        } catch (Exception e) {
            Log.e("VaultNotes", "Failed to schedule reminder for task " + taskId, e);
            return false;
        }
    }

    /**
     * Plant eine normale Terminerinnerung. Events erhalten weder AlarmClock noch
     * Persistent-Alarm; vergangene Termine und bereits verstrichene Vorlaufzeiten werden verworfen.
     */
    public boolean scheduleEventReminder(
            long eventId,
            String title,
            int year,
            int month,
            int day,
            int hour,
            int minute,
            int leadMinutes,
            boolean isDe
    ) {
        if (eventId < 0) return false;
        try {
            Calendar cal = Calendar.getInstance();
            cal.set(Calendar.YEAR, year);
            cal.set(Calendar.MONTH, month - 1);
            cal.set(Calendar.DAY_OF_MONTH, day);
            cal.set(Calendar.HOUR_OF_DAY, hour);
            cal.set(Calendar.MINUTE, minute);
            cal.set(Calendar.SECOND, 0);
            cal.set(Calendar.MILLISECOND, 0);

            long eventMillis = cal.getTimeInMillis();
            long now = System.currentTimeMillis();
            int safeLead = Math.max(0, leadMinutes);
            long triggerMillis = eventMillis - (safeLead * 60_000L);

            if (eventMillis <= now || triggerMillis <= now) {
                Log.w("VaultNotes", "Event reminder trigger/event time is in the past; skipping schedule for event " + eventId);
                cancelEventReminderPendingIntent(this, eventId);
                ReminderReceiver.removeScheduledEvent(this, eventId);
                return false;
            }

            boolean ok = scheduleEventTrigger(this, triggerMillis, eventId, title, safeLead, isDe);
            if (ok) {
                ReminderReceiver.saveScheduledEvent(
                        this,
                        eventId,
                        title,
                        year,
                        month,
                        day,
                        hour,
                        minute,
                        safeLead,
                        isDe,
                        triggerMillis,
                        eventMillis
                );
            }
            return ok;
        } catch (Exception e) {
            Log.e("VaultNotes", "Failed to schedule event reminder for event " + eventId, e);
            return false;
        }
    }

    /**
     * Bereinigt verwaiste Einträge aus dem Android-Spiegel und AlarmManager, die in der DB
     * nicht mehr als aktive Erinnerung existieren.
     */
    public void pruneOrphanedReminders(String activeTaskIdsCsv, String activeEventIdsCsv) {
        try {
            Set<Long> activeTasks = parseIdCsv(activeTaskIdsCsv);
            Set<Long> activeEvents = parseIdCsv(activeEventIdsCsv);
            List<long[]> stored = ReminderReceiver.getScheduledMirrorEntries(this);
            int pruned = 0;
            for (long[] pair : stored) {
                int kind = (int) pair[0];
                long id = pair[1];
                if (kind == ReminderReceiver.REMINDER_KIND_EVENT) {
                    if (!activeEvents.contains(id)) {
                        cancelEventReminder(id);
                        pruned++;
                    }
                } else {
                    if (!activeTasks.contains(id)) {
                        cancelReminder(id);
                        pruned++;
                    }
                }
            }
            if (pruned > 0) {
                Log.i("VaultNotes", "Pruned orphaned scheduled reminders=" + pruned);
            }
        } catch (Exception e) {
            Log.e("VaultNotes", "Failed to prune orphaned reminders", e);
        }
    }

    private static Set<Long> parseIdCsv(String csv) {
        Set<Long> ids = new HashSet<>();
        if (csv == null || csv.trim().isEmpty()) {
            return ids;
        }
        for (String part : csv.split(",")) {
            String trimmed = part.trim();
            if (trimmed.isEmpty()) continue;
            try {
                ids.add(Long.parseLong(trimmed));
            } catch (NumberFormatException ignored) {
            }
        }
        return ids;
    }

    public static boolean scheduleTrigger(
            Context context,
            long triggerMillis,
            long taskId,
            String title,
            int leadMinutes,
            boolean isDe,
            boolean isAlarm
    ) {
        try {
            AlarmManager am = (AlarmManager) context.getSystemService(Context.ALARM_SERVICE);
            if (am == null) return false;

            PendingIntent pi = buildReminderPendingIntent(
                    context,
                    taskId,
                    title,
                    leadMinutes,
                    isDe,
                    isAlarm,
                    PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE
            );
            if (pi == null) return false;

            boolean canExact = true;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                canExact = am.canScheduleExactAlarms();
            }

            if (isAlarm && canExact) {
                PendingIntent showPi = buildAlarmClockShowIntent(
                        context,
                        taskId,
                        PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE
                );
                am.setAlarmClock(new AlarmManager.AlarmClockInfo(triggerMillis, showPi), pi);
            } else if (canExact) {
                am.setExactAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, triggerMillis, pi);
            } else {
                am.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, triggerMillis, pi);
            }
            Log.i("VaultNotes", "Scheduled reminder for task " + taskId + " at " + triggerMillis
                    + " (exact=" + canExact + ", alarm=" + isAlarm + ")");
            return true;
        } catch (Exception e) {
            Log.e("VaultNotes", "Failed to schedule trigger for task " + taskId, e);
            return false;
        }
    }

    static boolean scheduleEventTrigger(
            Context context,
            long triggerMillis,
            long eventId,
            String title,
            int leadMinutes,
            boolean isDe
    ) {
        try {
            AlarmManager am = (AlarmManager) context.getSystemService(Context.ALARM_SERVICE);
            if (am == null) return false;

            PendingIntent pi = buildEventReminderPendingIntent(
                    context,
                    eventId,
                    title,
                    leadMinutes,
                    isDe,
                    PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE
            );
            if (pi == null) return false;

            boolean canExact = true;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                canExact = am.canScheduleExactAlarms();
            }

            if (canExact) {
                am.setExactAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, triggerMillis, pi);
            } else {
                am.setAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, triggerMillis, pi);
            }
            Log.i("VaultNotes", "Scheduled event reminder for event " + eventId + " at " + triggerMillis
                    + " (exact=" + canExact + ")");
            return true;
        } catch (Exception e) {
            Log.e("VaultNotes", "Failed to schedule event trigger for event " + eventId, e);
            return false;
        }
    }

    private static void cancelReminderPendingIntents(Context context, long taskId) {
        AlarmManager am = (AlarmManager) context.getSystemService(Context.ALARM_SERVICE);
        if (am == null) return;
        PendingIntent pi = buildReminderPendingIntent(
                context,
                taskId,
                "",
                0,
                true,
                false,
                PendingIntent.FLAG_NO_CREATE | PendingIntent.FLAG_IMMUTABLE
        );
        if (pi != null) {
            am.cancel(pi);
            pi.cancel();
        }
        PendingIntent showPi = buildAlarmClockShowIntent(
                context,
                taskId,
                PendingIntent.FLAG_NO_CREATE | PendingIntent.FLAG_IMMUTABLE
        );
        if (showPi != null) {
            am.cancel(showPi);
            showPi.cancel();
        }
    }

    private static void cancelEventReminderPendingIntent(Context context, long eventId) {
        AlarmManager am = (AlarmManager) context.getSystemService(Context.ALARM_SERVICE);
        if (am == null) return;
        PendingIntent pi = buildEventReminderPendingIntent(
                context,
                eventId,
                "",
                0,
                true,
                PendingIntent.FLAG_NO_CREATE | PendingIntent.FLAG_IMMUTABLE
        );
        if (pi != null) {
            am.cancel(pi);
            pi.cancel();
        }
    }

    public boolean cancelReminder(long taskId) {
        try {
            cancelReminderPendingIntents(this, taskId);
            ReminderReceiver.removeScheduledAlarm(this, taskId);
            boolean alarmStopped = ReminderReceiver.stopAlarmIfMatching(this, taskId);
            boolean reminderCancelled = ReminderReceiver.cancelTaskReminderNotification(this, taskId);
            Log.i("VaultNotes", "Cancelled reminder for task " + taskId);
            return alarmStopped && reminderCancelled;
        } catch (Exception e) {
            Log.e("VaultNotes", "Failed to cancel reminder for task " + taskId, e);
            return false;
        }
    }

    public boolean cancelEventReminder(long eventId) {
        try {
            cancelEventReminderPendingIntent(this, eventId);
            boolean reminderCancelled = ReminderReceiver.cancelEventReminderNotification(this, eventId);
            ReminderReceiver.removeScheduledEvent(this, eventId);
            Log.i("VaultNotes", "Cancelled reminder for event " + eventId);
            return reminderCancelled;
        } catch (Exception e) {
            Log.e("VaultNotes", "Failed to cancel reminder for event " + eventId, e);
            return false;
        }
    }

    public static PendingIntent buildReminderPendingIntent(
            Context context,
            long taskId,
            String title,
            int leadMinutes,
            boolean isDe,
            boolean isAlarm,
            int flags
    ) {
        Intent intent = new Intent(context, ReminderReceiver.class);
        intent.setData(Uri.parse("vaultnotes://reminder/" + taskId));
        intent.putExtra(ReminderReceiver.EXTRA_TASK_ID, taskId);
        intent.putExtra(ReminderReceiver.EXTRA_TITLE, title);
        intent.putExtra(ReminderReceiver.EXTRA_LEAD_MIN, leadMinutes);
        intent.putExtra(ReminderReceiver.EXTRA_IS_DE, isDe);
        intent.putExtra(ReminderReceiver.EXTRA_IS_ALARM, isAlarm);
        int requestCode = ReminderReceiver.scopedId(ReminderReceiver.KIND_ALARM_TRIGGER, taskId);
        return PendingIntent.getBroadcast(context, requestCode, intent, flags);
    }

    private static PendingIntent buildEventReminderPendingIntent(
            Context context,
            long eventId,
            String title,
            int leadMinutes,
            boolean isDe,
            int flags
    ) {
        Intent intent = new Intent(context, ReminderReceiver.class);
        intent.setData(Uri.parse("vaultnotes://event-reminder/" + eventId));
        intent.putExtra(ReminderReceiver.EXTRA_REMINDER_KIND, ReminderReceiver.REMINDER_KIND_EVENT);
        intent.putExtra(ReminderReceiver.EXTRA_EVENT_ID, eventId);
        intent.putExtra(ReminderReceiver.EXTRA_TITLE, title);
        intent.putExtra(ReminderReceiver.EXTRA_LEAD_MIN, leadMinutes);
        intent.putExtra(ReminderReceiver.EXTRA_IS_DE, isDe);
        intent.putExtra(ReminderReceiver.EXTRA_IS_ALARM, false);
        int requestCode = ReminderReceiver.eventScopedId(ReminderReceiver.KIND_EVENT_TRIGGER, eventId);
        return PendingIntent.getBroadcast(context, requestCode, intent, flags);
    }

    private static PendingIntent buildAlarmClockShowIntent(Context context, long taskId, int flags) {
        Intent showIntent = new Intent(context, MainActivity.class);
        showIntent.setFlags(Intent.FLAG_ACTIVITY_NEW_TASK | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        showIntent.setData(Uri.parse("vaultnotes://task/" + taskId));
        showIntent.putExtra(ReminderReceiver.EXTRA_TASK_ID, taskId);
        int requestCode = ReminderReceiver.scopedId(ReminderReceiver.KIND_ALARM_CLOCK_UI, taskId);
        return PendingIntent.getActivity(context, requestCode, showIntent, flags);
    }

    @TargetApi(Build.VERSION_CODES.R)
    private static final class Api30WindowHelper {
        static void configureEdgeToEdge(Window window) {
            window.setDecorFitsSystemWindows(false);
            WindowInsetsController controller = window.getInsetsController();
            if (controller != null) {
                controller.setSystemBarsAppearance(
                        0,
                        WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                                | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS
                );
            }
        }

        static int[] getSystemAndImeInsetsPx(WindowInsets insets) {
            Insets topBars = insets.getInsets(
                    WindowInsets.Type.statusBars() | WindowInsets.Type.displayCutout()
            );
            Insets navBars = insets.getInsets(WindowInsets.Type.navigationBars());
            Insets ime = insets.getInsets(WindowInsets.Type.ime());
            boolean imeVisible = insets.isVisible(WindowInsets.Type.ime());
            int imePx = imeVisible ? Math.max(0, ime.bottom) : 0;
            return new int[]{topBars.top, navBars.bottom, imePx};
        }
    }
}
