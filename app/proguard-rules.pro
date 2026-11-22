# Keep VaultNotes Android entrypoints referenced by AndroidManifest.xml and NativeActivity
-keep public class com.vaultnotes.app.MainActivity extends android.app.NativeActivity {
    *;
}
-keep public class com.vaultnotes.app.AlarmActivity
-keep public class com.vaultnotes.app.ReminderReceiver
-keep public class com.vaultnotes.app.BootReceiver

# Explicitly preserve all JNI methods invoked from Rust (android_bridge.rs)
-keepclassmembers class com.vaultnotes.app.MainActivity {
    public java.lang.String getCurrentLocalDateTime();
    public boolean scheduleReminder(long, java.lang.String, int, int, int, int, int, int, boolean, boolean);
    public void cancelReminder(long);
    public int[] getSystemInsetsDp();
    public boolean hasNotificationPermission();
    public boolean requestNotificationPermission();
    public boolean canScheduleExactAlarms();
    public boolean canUseFullScreenIntent();
    public void openNotificationSettings();
    public void openExactAlarmSettings();
    public void openFullscreenIntentSettings();
    public java.lang.String takePendingSharedText();
    public long takePendingOpenTaskId();
    public java.lang.String takePendingAction();
    public void shareText(java.lang.String, java.lang.String);
    public boolean startExportDocument(java.lang.String, java.lang.String);
    public int pollSafExportStatus();
    public boolean startImportDocument();
    public java.lang.String pollSafImportResult();
    public int pollSafImportStatus();
}

# Preserve NativeActivity base hooks used by android-activity
-keep class android.app.NativeActivity {
    *;
}
