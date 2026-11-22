package com.vaultnotes.app;

import android.annotation.SuppressLint;
import android.annotation.TargetApi;
import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.graphics.Color;
import android.graphics.Insets;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;

public class AlarmActivity extends Activity {
    private static final long KEEP_SCREEN_ON_TIMEOUT_MS = 5 * 60_000L;

    private TextView badgeView;
    private TextView titleView;
    private TextView subtitleView;
    private Button stopButton;
    private Button snoozeButton;

    private long taskId = -1L;
    private String taskTitle = "VaultNotes";
    private boolean isDe = true;
    private boolean receiverRegistered = false;

    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final Runnable clearKeepScreenOnRunnable = () -> {
        if (!isFinishing() && !isDestroyed()) {
            getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        }
    };

    private Object backInvokedCallback;

    private final BroadcastReceiver stoppedReceiver = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            long stoppedTaskId = intent != null ? intent.getLongExtra(ReminderReceiver.EXTRA_TASK_ID, -1L) : -1L;
            if (stoppedTaskId < 0 || taskId < 0 || stoppedTaskId == taskId) {
                finish();
            }
        }
    };

    @Override
    @SuppressWarnings("deprecation")
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        applyEdgeToEdge();

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O_MR1) {
            setShowWhenLocked(true);
            setTurnScreenOn(true);
        } else {
            getWindow().addFlags(
                    WindowManager.LayoutParams.FLAG_SHOW_WHEN_LOCKED
                            | WindowManager.LayoutParams.FLAG_TURN_SCREEN_ON
            );
        }
        armKeepScreenOnTimeout();

        buildUi();
        bindIntent(getIntent());

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            backInvokedCallback = Api33BackHelper.register(this);
        }

        registerStoppedReceiver();
        receiverRegistered = true;
    }

    @SuppressLint("UnspecifiedRegisterReceiverFlag")
    private void registerStoppedReceiver() {
        IntentFilter filter = new IntentFilter(ReminderReceiver.ACTION_ALARM_STOPPED);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            registerReceiver(stoppedReceiver, filter, Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(stoppedReceiver, filter);
        }
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        armKeepScreenOnTimeout();
        bindIntent(intent);
    }

    private void armKeepScreenOnTimeout() {
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        mainHandler.removeCallbacks(clearKeepScreenOnRunnable);
        mainHandler.postDelayed(clearKeepScreenOnRunnable, KEEP_SCREEN_ON_TIMEOUT_MS);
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

    private void buildUi() {
        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setGravity(Gravity.CENTER);
        root.setBackgroundColor(Color.parseColor("#0F111A"));
        final int basePadH = dp(28);
        final int basePadV = dp(40);
        root.setPadding(basePadH, basePadV, basePadH, basePadV);

        root.setOnApplyWindowInsetsListener((v, insets) -> {
            int left = 0;
            int top = 0;
            int right = 0;
            int bottom = 0;
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                int[] sys = Api30WindowHelper.getSystemBarAndCutoutInsets(insets);
                left = sys[0];
                top = sys[1];
                right = sys[2];
                bottom = sys[3];
            } else {
                @SuppressWarnings("deprecation")
                int sLeft = insets.getSystemWindowInsetLeft();
                @SuppressWarnings("deprecation")
                int sTop = insets.getSystemWindowInsetTop();
                @SuppressWarnings("deprecation")
                int sRight = insets.getSystemWindowInsetRight();
                @SuppressWarnings("deprecation")
                int sBottom = insets.getSystemWindowInsetBottom();
                left = sLeft;
                top = sTop;
                right = sRight;
                bottom = sBottom;
            }
            v.setPadding(basePadH + left, basePadV + top, basePadH + right, basePadV + bottom);
            return insets;
        });

        badgeView = new TextView(this);
        badgeView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 12);
        badgeView.setTypeface(Typeface.DEFAULT_BOLD);
        badgeView.setTextColor(Color.WHITE);
        badgeView.setPadding(dp(14), dp(6), dp(14), dp(6));
        badgeView.setBackground(pillDrawable(Color.parseColor("#EF4444"), dp(16)));
        LinearLayout.LayoutParams badgeLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
        );
        badgeLp.bottomMargin = dp(24);
        root.addView(badgeView, badgeLp);

        TextView clockIcon = new TextView(this);
        clockIcon.setText("⏰");
        clockIcon.setTextSize(TypedValue.COMPLEX_UNIT_SP, 64);
        clockIcon.setGravity(Gravity.CENTER);
        LinearLayout.LayoutParams iconLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.WRAP_CONTENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
        );
        iconLp.bottomMargin = dp(20);
        root.addView(clockIcon, iconLp);

        titleView = new TextView(this);
        titleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 28);
        titleView.setTypeface(Typeface.DEFAULT_BOLD);
        titleView.setTextColor(Color.WHITE);
        titleView.setGravity(Gravity.CENTER);
        LinearLayout.LayoutParams titleLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
        );
        titleLp.bottomMargin = dp(10);
        root.addView(titleView, titleLp);

        subtitleView = new TextView(this);
        subtitleView.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16);
        subtitleView.setTextColor(Color.parseColor("#9CA3AF"));
        subtitleView.setGravity(Gravity.CENTER);
        LinearLayout.LayoutParams subLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                LinearLayout.LayoutParams.WRAP_CONTENT
        );
        subLp.bottomMargin = dp(48);
        root.addView(subtitleView, subLp);

        stopButton = new Button(this);
        stopButton.setAllCaps(false);
        stopButton.setTextSize(TypedValue.COMPLEX_UNIT_SP, 18);
        stopButton.setTypeface(Typeface.DEFAULT_BOLD);
        stopButton.setTextColor(Color.WHITE);
        stopButton.setBackground(pillDrawable(Color.parseColor("#EF4444"), dp(28)));
        stopButton.setOnClickListener(this::onStopClicked);
        LinearLayout.LayoutParams stopLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                dp(60)
        );
        stopLp.bottomMargin = dp(16);
        root.addView(stopButton, stopLp);

        snoozeButton = new Button(this);
        snoozeButton.setAllCaps(false);
        snoozeButton.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16);
        snoozeButton.setTypeface(Typeface.DEFAULT_BOLD);
        snoozeButton.setTextColor(Color.WHITE);
        snoozeButton.setBackground(pillDrawable(Color.parseColor("#1D2233"), dp(26)));
        snoozeButton.setOnClickListener(this::onSnoozeClicked);
        LinearLayout.LayoutParams snoozeLp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT,
                dp(54)
        );
        root.addView(snoozeButton, snoozeLp);

        setContentView(root);
        root.requestApplyInsets();
    }

    private void bindIntent(Intent intent) {
        if (intent == null) return;
        taskId = intent.getLongExtra(ReminderReceiver.EXTRA_TASK_ID, -1L);
        String t = intent.getStringExtra(ReminderReceiver.EXTRA_TITLE);
        taskTitle = (t != null && !t.trim().isEmpty()) ? t : "VaultNotes";
        int leadMin = intent.getIntExtra(ReminderReceiver.EXTRA_LEAD_MIN, 0);
        isDe = intent.getBooleanExtra(ReminderReceiver.EXTRA_IS_DE, true);

        badgeView.setText(isDe ? "HOHE PRIORITÄT · ALARM" : "HIGH PRIORITY · ALARM");
        titleView.setText(taskTitle);
        if (leadMin > 0) {
            subtitleView.setText(isDe ? ("In " + leadMin + " Min. fällig") : ("Due in " + leadMin + " min"));
        } else {
            subtitleView.setText(isDe ? "Jetzt fällig" : "Due now");
        }
        stopButton.setText(isDe ? "ALARM BEENDEN" : "STOP ALARM");
        snoozeButton.setText(isDe ? "+5 Min schlummern" : "Snooze +5 min");
    }

    private void onStopClicked(View v) {
        Intent intent = new Intent(this, ReminderReceiver.class);
        intent.setAction(ReminderReceiver.ACTION_ALARM_STOP);
        intent.putExtra(ReminderReceiver.EXTRA_TASK_ID, taskId);
        sendBroadcast(intent);
        finish();
    }

    private void onSnoozeClicked(View v) {
        Intent intent = new Intent(this, ReminderReceiver.class);
        intent.setAction(ReminderReceiver.ACTION_ALARM_SNOOZE);
        intent.putExtra(ReminderReceiver.EXTRA_TASK_ID, taskId);
        intent.putExtra(ReminderReceiver.EXTRA_TITLE, taskTitle);
        intent.putExtra(ReminderReceiver.EXTRA_IS_DE, isDe);
        sendBroadcast(intent);
        finish();
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onBackPressed() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            // Require explicit Stop or Snooze action to dismiss the alarm.
            return;
        }
        super.onBackPressed();
    }

    @Override
    protected void onDestroy() {
        mainHandler.removeCallbacks(clearKeepScreenOnRunnable);
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU && backInvokedCallback != null) {
            Api33BackHelper.unregister(this, backInvokedCallback);
            backInvokedCallback = null;
        }
        if (receiverRegistered) {
            try {
                unregisterReceiver(stoppedReceiver);
            } catch (Exception ignored) {
            }
            receiverRegistered = false;
        }
        super.onDestroy();
    }

    private GradientDrawable pillDrawable(int color, int radiusPx) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(color);
        d.setCornerRadius(radiusPx);
        return d;
    }

    private int dp(int value) {
        return Math.round(TypedValue.applyDimension(
                TypedValue.COMPLEX_UNIT_DIP,
                value,
                getResources().getDisplayMetrics()
        ));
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

        static int[] getSystemBarAndCutoutInsets(WindowInsets insets) {
            Insets sys = insets.getInsets(
                    WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout()
            );
            return new int[]{sys.left, sys.top, sys.right, sys.bottom};
        }
    }

    @TargetApi(Build.VERSION_CODES.TIRAMISU)
    private static final class Api33BackHelper {
        static Object register(Activity activity) {
            OnBackInvokedCallback cb = () -> {
                // Require explicit Stop or Snooze action to dismiss the alarm.
            };
            activity.getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT,
                    cb
            );
            return cb;
        }

        static void unregister(Activity activity, Object cbObj) {
            if (cbObj instanceof OnBackInvokedCallback) {
                try {
                    activity.getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback((OnBackInvokedCallback) cbObj);
                } catch (Exception ignored) {
                }
            }
        }
    }
}
