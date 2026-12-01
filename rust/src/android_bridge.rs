//! Safe JNI bridge to `MainActivity` for Android local time, WindowInsets, permissions,
//! reminders/alarms, share intents, shortcuts, and SAF document export/import.

use std::time::{SystemTime, UNIX_EPOCH};

fn utc_date_time_from_timestamp(unix_secs: i64) -> (i32, i32, i32, i32, i32) {
    let days = unix_secs.div_euclid(86_400);
    let secs_of_day = unix_secs.rem_euclid(86_400);
    let hour = (secs_of_day / 3_600) as i32;
    let minute = ((secs_of_day % 3_600) / 60) as i32;

    // Howard Hinnant's civil_from_days algorithm (days since 1970-01-01)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = (y + if m <= 2 { 1 } else { 0 }) as i32;

    (year, m as i32, d as i32, hour, minute)
}

fn utc_date_time_now() -> (i32, i32, i32, i32, i32) {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    utc_date_time_from_timestamp(secs)
}

#[cfg(target_os = "android")]
mod imp {
    use jni::objects::{GlobalRef, JIntArray, JObject, JString, JValue};
    use jni::{JNIEnv, JavaVM};
    use std::sync::{Arc, Mutex};

    struct AndroidBridge {
        vm: JavaVM,
        activity: GlobalRef,
    }

    static BRIDGE: Mutex<Option<Arc<AndroidBridge>>> = Mutex::new(None);

    pub fn init(app: &slint::android::AndroidApp) {
        let vm_ptr = app.vm_as_ptr() as *mut jni::sys::JavaVM;
        let act_ptr = app.activity_as_ptr() as jni::sys::jobject;
        if vm_ptr.is_null() || act_ptr.is_null() {
            log::error!("AndroidBridge: null VM or activity pointer");
            return;
        }
        unsafe {
            let Ok(vm) = JavaVM::from_raw(vm_ptr) else {
                log::error!("AndroidBridge: JavaVM::from_raw failed");
                return;
            };
            let global = {
                let Ok(env) = vm.attach_current_thread() else {
                    log::error!("AndroidBridge: attach_current_thread failed");
                    return;
                };
                let obj = JObject::from_raw(act_ptr);
                if obj.is_null() {
                    log::error!("AndroidBridge: activity object is null");
                    return;
                }
                match env.new_global_ref(&obj) {
                    Ok(g) => g,
                    Err(e) => {
                        log::error!("AndroidBridge: new_global_ref failed: {:?}", e);
                        let _ = env.exception_clear();
                        return;
                    }
                }
            };
            let old_bridge = {
                let mut guard = match BRIDGE.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                guard.replace(Arc::new(AndroidBridge {
                    vm,
                    activity: global,
                }))
            };
            drop(old_bridge);
            log::info!("AndroidBridge initialized");
        }
    }

    fn with_activity<T, F>(op_name: &str, f: F) -> Option<T>
    where
        F: FnOnce(&mut JNIEnv<'_>, &JObject<'static>) -> jni::errors::Result<T>,
    {
        let bridge = {
            let guard = match BRIDGE.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.as_ref().cloned()?
        };
        let Ok(mut env) = bridge.vm.attach_current_thread() else {
            log::error!("AndroidBridge {}: attach_current_thread failed", op_name);
            return None;
        };
        let activity = bridge.activity.as_obj();
        if activity.is_null() {
            log::error!("AndroidBridge {}: activity reference is null", op_name);
            return None;
        }
        match env.with_local_frame(16, |frame_env| f(frame_env, activity)) {
            Ok(val) => Some(val),
            Err(e) => {
                log::error!("AndroidBridge {} failed: {:?}", op_name, e);
                let _ = env.exception_clear();
                None
            }
        }
    }

    fn call_bool_method(method: &str) -> Option<bool> {
        with_activity(method, |env, activity| {
            let val = env.call_method(activity, method, "()Z", &[])?;
            val.z()
        })
    }

    fn call_void_method(method: &str) {
        let _ = with_activity(method, |env, activity| {
            env.call_method(activity, method, "()V", &[])?;
            Ok(())
        });
    }

    fn call_nullable_string_method(method: &str) -> Option<String> {
        with_activity(method, |env, activity| {
            let val = env.call_method(activity, method, "()Ljava/lang/String;", &[])?;
            let obj = val.l()?;
            if obj.is_null() {
                return Ok(None);
            }
            let jstr = JString::from(obj);
            let s: String = env.get_string(&jstr)?.into();
            Ok(Some(s))
        })
        .flatten()
    }

    pub fn get_local_date_time() -> Option<(i32, i32, i32, i32, i32)> {
        let s = call_nullable_string_method("getCurrentLocalDateTime")?;
        let parts: Vec<i32> = s.split('-').filter_map(|p| p.parse().ok()).collect();
        if parts.len() == 5 {
            Some((parts[0], parts[1], parts[2], parts[3], parts[4]))
        } else {
            None
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn schedule_reminder(
        task_id: i64,
        title: &str,
        year: i32,
        month: i32,
        day: i32,
        hour: i32,
        minute: i32,
        lead_minutes: i32,
        is_de: bool,
        is_alarm: bool,
        recurrence: i32,
        recur_days: i32,
    ) -> bool {
        with_activity("scheduleReminder", |env, activity| {
            let jtitle = env.new_string(title)?;
            let val = env.call_method(
                activity,
                "scheduleReminder",
                "(JLjava/lang/String;IIIIIIZZII)Z",
                &[
                    JValue::Long(task_id),
                    JValue::Object(&jtitle),
                    JValue::Int(year),
                    JValue::Int(month),
                    JValue::Int(day),
                    JValue::Int(hour),
                    JValue::Int(minute),
                    JValue::Int(lead_minutes),
                    JValue::Bool(if is_de { 1 } else { 0 }),
                    JValue::Bool(if is_alarm { 1 } else { 0 }),
                    JValue::Int(recurrence),
                    JValue::Int(recur_days),
                ],
            )?;
            val.z()
        })
        .unwrap_or(false)
    }

    pub fn prune_orphaned_reminders(active_task_ids: &[i64], active_event_ids: &[i64]) {
        let task_csv = active_task_ids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let event_csv = active_event_ids
            .iter()
            .map(i64::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let _ = with_activity("pruneOrphanedReminders", |env, activity| {
            let jtasks = env.new_string(&task_csv)?;
            let jevents = env.new_string(&event_csv)?;
            env.call_method(
                activity,
                "pruneOrphanedReminders",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[JValue::Object(&jtasks), JValue::Object(&jevents)],
            )?;
            Ok(())
        });
    }

    pub fn cancel_reminder(task_id: i64) -> bool {
        with_activity("cancelReminder", |env, activity| {
            let val =
                env.call_method(activity, "cancelReminder", "(J)Z", &[JValue::Long(task_id)])?;
            val.z()
        })
        .unwrap_or(false)
    }

    pub fn schedule_event_reminder(
        event_id: i64,
        title: &str,
        year: i32,
        month: i32,
        day: i32,
        hour: i32,
        minute: i32,
        lead_minutes: i32,
        is_de: bool,
    ) -> bool {
        with_activity("scheduleEventReminder", |env, activity| {
            let jtitle = env.new_string(title)?;
            let val = env.call_method(
                activity,
                "scheduleEventReminder",
                "(JLjava/lang/String;IIIIIIZ)Z",
                &[
                    JValue::Long(event_id),
                    JValue::Object(&jtitle),
                    JValue::Int(year),
                    JValue::Int(month),
                    JValue::Int(day),
                    JValue::Int(hour),
                    JValue::Int(minute),
                    JValue::Int(lead_minutes),
                    JValue::Bool(if is_de { 1 } else { 0 }),
                ],
            )?;
            val.z()
        })
        .unwrap_or(false)
    }

    pub fn cancel_event_reminder(event_id: i64) -> bool {
        with_activity("cancelEventReminder", |env, activity| {
            let val = env.call_method(
                activity,
                "cancelEventReminder",
                "(J)Z",
                &[JValue::Long(event_id)],
            )?;
            val.z()
        })
        .unwrap_or(false)
    }

    pub fn get_system_insets_dp() -> (i32, i32, i32) {
        with_activity("getSystemInsetsDp", |env, activity| {
            let val = env.call_method(activity, "getSystemInsetsDp", "()[I", &[])?;
            let obj = val.l()?;
            if obj.is_null() {
                return Ok((0, 0, 0));
            }
            let arr = JIntArray::from(obj);
            let len = env.get_array_length(&arr)?;
            if len < 3 {
                return Ok((0, 0, 0));
            }
            let mut buf = [0i32; 3];
            env.get_int_array_region(&arr, 0, &mut buf)?;
            Ok((buf[0], buf[1], buf[2]))
        })
        .unwrap_or((0, 0, 0))
    }

    pub fn get_system_language() -> Option<String> {
        call_nullable_string_method("getSystemLanguage")
    }

    pub fn has_notification_permission() -> bool {
        call_bool_method("hasNotificationPermission").unwrap_or(false)
    }

    pub fn request_notification_permission() -> bool {
        call_bool_method("requestNotificationPermission").unwrap_or(false)
    }

    pub fn can_schedule_exact_alarms() -> bool {
        call_bool_method("canScheduleExactAlarms").unwrap_or(false)
    }

    pub fn can_use_full_screen_intent() -> bool {
        call_bool_method("canUseFullScreenIntent").unwrap_or(false)
    }

    pub fn open_notification_settings() {
        call_void_method("openNotificationSettings");
    }

    pub fn open_exact_alarm_settings() {
        call_void_method("openExactAlarmSettings");
    }

    pub fn open_fullscreen_intent_settings() {
        call_void_method("openFullscreenIntentSettings");
    }

    pub fn take_pending_shared_text() -> Option<String> {
        call_nullable_string_method("takePendingSharedText")
    }

    pub fn take_pending_open_task_id() -> Option<i64> {
        with_activity("takePendingOpenTaskId", |env, activity| {
            let val = env.call_method(activity, "takePendingOpenTaskId", "()J", &[])?;
            val.j()
        })
        .filter(|&id| id >= 0)
    }

    pub fn take_pending_open_event_id() -> Option<i64> {
        with_activity("takePendingOpenEventId", |env, activity| {
            let val = env.call_method(activity, "takePendingOpenEventId", "()J", &[])?;
            val.j()
        })
        .filter(|&id| id >= 0)
    }

    pub fn take_pending_action() -> Option<String> {
        call_nullable_string_method("takePendingAction")
    }

    pub fn share_text(title: &str, body: &str) {
        let _ = with_activity("shareText", |env, activity| {
            let jtitle = env.new_string(title)?;
            let jbody = env.new_string(body)?;
            env.call_method(
                activity,
                "shareText",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[JValue::Object(&jtitle), JValue::Object(&jbody)],
            )?;
            Ok(())
        });
    }

    pub fn start_export_document(suggested_name: &str, content: &str) -> bool {
        with_activity("startExportDocument", |env, activity| {
            let jname = env.new_string(suggested_name)?;
            let jcontent = env.new_string(content)?;
            let val = env.call_method(
                activity,
                "startExportDocument",
                "(Ljava/lang/String;Ljava/lang/String;)Z",
                &[JValue::Object(&jname), JValue::Object(&jcontent)],
            )?;
            val.z()
        })
        .unwrap_or(false)
    }

    pub fn poll_saf_export_status() -> Option<i32> {
        with_activity("pollSafExportStatus", |env, activity| {
            let val = env.call_method(activity, "pollSafExportStatus", "()I", &[])?;
            val.i()
        })
        .and_then(|code| match code {
            1 | -1 | -2 => Some(code),
            _ => None,
        })
    }

    pub fn start_import_document() -> bool {
        call_bool_method("startImportDocument").unwrap_or(false)
    }

    pub fn poll_saf_import_result() -> Option<String> {
        call_nullable_string_method("pollSafImportResult")
    }

    pub fn poll_saf_import_status() -> Option<i32> {
        with_activity("pollSafImportStatus", |env, activity| {
            let val = env.call_method(activity, "pollSafImportStatus", "()I", &[])?;
            val.i()
        })
        .and_then(|code| match code {
            1 | -1 | -2 => Some(code),
            _ => None,
        })
    }
}

#[cfg(not(target_os = "android"))]
mod imp {
    #[cfg(test)]
    use std::cell::RefCell;

    #[cfg(test)]
    thread_local! {
        pub(super) static TEST_SCHEDULED_REMINDERS: RefCell<Vec<(bool, i64)>> = RefCell::new(Vec::new());
        pub(super) static TEST_CANCELLED_REMINDERS: RefCell<Vec<(bool, i64)>> = RefCell::new(Vec::new());
        pub(super) static TEST_CANCEL_FAILURES: RefCell<Vec<(bool, i64)>> = RefCell::new(Vec::new());
        pub(super) static TEST_PRUNED_SNAPSHOTS: RefCell<Vec<(Vec<i64>, Vec<i64>)>> = const { RefCell::new(Vec::new()) };
    }

    pub fn get_local_date_time() -> Option<(i32, i32, i32, i32, i32)> {
        None
    }

    #[allow(clippy::too_many_arguments)]
    pub fn schedule_reminder(
        _task_id: i64,
        _title: &str,
        _year: i32,
        _month: i32,
        _day: i32,
        _hour: i32,
        _minute: i32,
        _lead_minutes: i32,
        _is_de: bool,
        _is_alarm: bool,
        _recurrence: i32,
        _recur_days: i32,
    ) -> bool {
        #[cfg(test)]
        TEST_SCHEDULED_REMINDERS.with(|items| items.borrow_mut().push((false, _task_id)));
        false
    }

    pub fn prune_orphaned_reminders(_active_task_ids: &[i64], _active_event_ids: &[i64]) {
        #[cfg(test)]
        TEST_PRUNED_SNAPSHOTS.with(|items| {
            items
                .borrow_mut()
                .push((_active_task_ids.to_vec(), _active_event_ids.to_vec()))
        });
    }

    pub fn cancel_reminder(_task_id: i64) -> bool {
        #[cfg(test)]
        {
            TEST_CANCELLED_REMINDERS.with(|items| items.borrow_mut().push((false, _task_id)));
            return !TEST_CANCEL_FAILURES.with(|items| items.borrow().contains(&(false, _task_id)));
        }
        #[cfg(not(test))]
        true
    }

    pub fn schedule_event_reminder(
        _event_id: i64,
        _title: &str,
        _year: i32,
        _month: i32,
        _day: i32,
        _hour: i32,
        _minute: i32,
        _lead_minutes: i32,
        _is_de: bool,
    ) -> bool {
        #[cfg(test)]
        TEST_SCHEDULED_REMINDERS.with(|items| items.borrow_mut().push((true, _event_id)));
        false
    }

    pub fn cancel_event_reminder(_event_id: i64) -> bool {
        #[cfg(test)]
        {
            TEST_CANCELLED_REMINDERS.with(|items| items.borrow_mut().push((true, _event_id)));
            return !TEST_CANCEL_FAILURES.with(|items| items.borrow().contains(&(true, _event_id)));
        }
        #[cfg(not(test))]
        true
    }

    pub fn get_system_insets_dp() -> (i32, i32, i32) {
        (0, 0, 0)
    }

    pub fn get_system_language() -> Option<String> {
        None
    }

    pub fn has_notification_permission() -> bool {
        true
    }

    pub fn request_notification_permission() -> bool {
        true
    }

    pub fn can_schedule_exact_alarms() -> bool {
        true
    }

    pub fn can_use_full_screen_intent() -> bool {
        true
    }

    pub fn open_notification_settings() {}

    pub fn open_exact_alarm_settings() {}

    pub fn open_fullscreen_intent_settings() {}

    pub fn take_pending_shared_text() -> Option<String> {
        None
    }

    pub fn take_pending_open_task_id() -> Option<i64> {
        None
    }

    pub fn take_pending_open_event_id() -> Option<i64> {
        None
    }

    pub fn take_pending_action() -> Option<String> {
        None
    }

    pub fn share_text(_title: &str, _body: &str) {}

    pub fn start_export_document(_suggested_name: &str, _content: &str) -> bool {
        false
    }

    pub fn poll_saf_export_status() -> Option<i32> {
        None
    }

    pub fn start_import_document() -> bool {
        false
    }

    pub fn poll_saf_import_result() -> Option<String> {
        None
    }

    pub fn poll_saf_import_status() -> Option<i32> {
        None
    }
}

#[cfg(test)]
pub fn clear_test_scheduled_reminders() {
    #[cfg(not(target_os = "android"))]
    imp::TEST_SCHEDULED_REMINDERS.with(|items| items.borrow_mut().clear());
}

#[cfg(test)]
pub fn take_test_scheduled_reminders() -> Vec<(bool, i64)> {
    #[cfg(not(target_os = "android"))]
    {
        imp::TEST_SCHEDULED_REMINDERS.with(|items| std::mem::take(&mut *items.borrow_mut()))
    }
    #[cfg(target_os = "android")]
    {
        Vec::new()
    }
}

#[cfg(target_os = "android")]
pub fn init(app: &slint::android::AndroidApp) {
    imp::init(app);
}

pub fn get_local_date_time() -> (i32, i32, i32, i32, i32) {
    imp::get_local_date_time().unwrap_or_else(utc_date_time_now)
}

#[allow(clippy::too_many_arguments)]
pub fn schedule_reminder(
    task_id: i64,
    title: &str,
    year: i32,
    month: i32,
    day: i32,
    hour: i32,
    minute: i32,
    lead_minutes: i32,
    is_de: bool,
    is_alarm: bool,
    recurrence: i32,
    recur_days: i32,
) -> bool {
    imp::schedule_reminder(
        task_id,
        title,
        year,
        month,
        day,
        hour,
        minute,
        lead_minutes,
        is_de,
        is_alarm,
        recurrence,
        recur_days,
    )
}

pub fn prune_orphaned_reminders(active_task_ids: &[i64], active_event_ids: &[i64]) {
    imp::prune_orphaned_reminders(active_task_ids, active_event_ids);
}

pub fn cancel_reminder(task_id: i64) -> bool {
    imp::cancel_reminder(task_id)
}

#[allow(clippy::too_many_arguments)]
pub fn schedule_event_reminder(
    event_id: i64,
    title: &str,
    year: i32,
    month: i32,
    day: i32,
    hour: i32,
    minute: i32,
    lead_minutes: i32,
    is_de: bool,
) -> bool {
    imp::schedule_event_reminder(
        event_id,
        title,
        year,
        month,
        day,
        hour,
        minute,
        lead_minutes,
        is_de,
    )
}

pub fn cancel_event_reminder(event_id: i64) -> bool {
    imp::cancel_event_reminder(event_id)
}

pub fn get_system_insets_dp() -> (i32, i32, i32) {
    imp::get_system_insets_dp()
}

/// ISO-639-1 language code of the Android system locale (e.g. "de"), if available.
pub fn get_system_language() -> Option<String> {
    imp::get_system_language()
}

pub fn has_notification_permission() -> bool {
    imp::has_notification_permission()
}

pub fn request_notification_permission() -> bool {
    imp::request_notification_permission()
}

pub fn can_schedule_exact_alarms() -> bool {
    imp::can_schedule_exact_alarms()
}

pub fn can_use_full_screen_intent() -> bool {
    imp::can_use_full_screen_intent()
}

pub fn open_notification_settings() {
    imp::open_notification_settings();
}

pub fn open_exact_alarm_settings() {
    imp::open_exact_alarm_settings();
}

pub fn open_fullscreen_intent_settings() {
    imp::open_fullscreen_intent_settings();
}

pub fn take_pending_shared_text() -> Option<String> {
    imp::take_pending_shared_text()
}

pub fn take_pending_open_task_id() -> Option<i64> {
    imp::take_pending_open_task_id()
}

pub fn take_pending_open_event_id() -> Option<i64> {
    imp::take_pending_open_event_id()
}

pub fn take_pending_action() -> Option<String> {
    imp::take_pending_action()
}

pub fn share_text(title: &str, body: &str) {
    imp::share_text(title, body);
}

pub fn start_export_document(suggested_name: &str, content: &str) -> bool {
    imp::start_export_document(suggested_name, content)
}

pub fn poll_saf_export_status() -> Option<i32> {
    imp::poll_saf_export_status()
}

pub fn start_import_document() -> bool {
    imp::start_import_document()
}

pub fn poll_saf_import_result() -> Option<String> {
    imp::poll_saf_import_result()
}

pub fn poll_saf_import_status() -> Option<i32> {
    imp::poll_saf_import_status()
}

#[cfg(test)]
pub fn clear_test_cancelled_reminders() {
    #[cfg(not(target_os = "android"))]
    imp::TEST_CANCELLED_REMINDERS.with(|items| items.borrow_mut().clear());
}

#[cfg(test)]
pub fn take_test_cancelled_reminders() -> Vec<(bool, i64)> {
    #[cfg(not(target_os = "android"))]
    {
        imp::TEST_CANCELLED_REMINDERS.with(|items| std::mem::take(&mut *items.borrow_mut()))
    }
    #[cfg(target_os = "android")]
    {
        Vec::new()
    }
}

#[cfg(test)]
pub fn clear_test_cancel_failures() {
    #[cfg(not(target_os = "android"))]
    imp::TEST_CANCEL_FAILURES.with(|items| items.borrow_mut().clear());
}

#[cfg(test)]
pub fn set_test_cancel_failure(is_event: bool, id: i64) {
    #[cfg(not(target_os = "android"))]
    imp::TEST_CANCEL_FAILURES.with(|items| items.borrow_mut().push((is_event, id)));
}

#[cfg(test)]
pub fn clear_test_pruned_snapshots() {
    #[cfg(not(target_os = "android"))]
    imp::TEST_PRUNED_SNAPSHOTS.with(|items| items.borrow_mut().clear());
}

#[cfg(test)]
pub fn take_test_pruned_snapshots() -> Vec<(Vec<i64>, Vec<i64>)> {
    #[cfg(not(target_os = "android"))]
    {
        imp::TEST_PRUNED_SNAPSHOTS.with(|items| std::mem::take(&mut *items.borrow_mut()))
    }
    #[cfg(target_os = "android")]
    {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_civil_epoch_and_leap_dates() {
        assert_eq!(utc_date_time_from_timestamp(0), (1970, 1, 1, 0, 0));
        // 2024-02-29 14:35:00 UTC = 1709217300
        assert_eq!(
            utc_date_time_from_timestamp(1_709_217_300),
            (2024, 2, 29, 14, 35)
        );
        // 2026-11-21 16:54:00 UTC = 1795280040
        assert_eq!(
            utc_date_time_from_timestamp(1_795_280_040),
            (2026, 11, 21, 16, 54)
        );
    }

    #[test]
    fn fallback_local_date_time_is_dynamic_and_valid() {
        let (y, m, d, h, min) = get_local_date_time();
        assert!(y >= 2024);
        assert!((1..=12).contains(&m));
        assert!((1..=31).contains(&d));
        assert!((0..=23).contains(&h));
        assert!((0..=59).contains(&min));
    }
}
