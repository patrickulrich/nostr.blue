use serde_json::Value;

use nostrblue_platform::android_jni::{
    call_static_string_method, call_static_string_method_with_string_arg,
    call_static_string_method_with_two_string_args, main_activity_class, with_attached_env,
};

use super::types::GoogleAuthResult;

/// Call one of `MainActivity`'s Google Drive methods, each of which answers
/// with a JSON string (or an `"error:..."`/`{"error":...}` payload). The
/// call runs through the shared JNI bridge: a local-reference frame, no
/// exception left pending, no null reference reaching `get_string`.
fn call_drive(method: &str, arg1: Option<&str>, arg2: Option<&str>) -> Result<String, String> {
    with_attached_env(|env, context| {
        let class = main_activity_class(env, context)?;
        match (arg1, arg2) {
            (None, None) => call_static_string_method(env, &class, method),
            (Some(a1), None) => call_static_string_method_with_string_arg(env, &class, method, a1),
            (Some(a1), Some(a2)) => {
                call_static_string_method_with_two_string_args(env, &class, method, a1, a2)
            }
            (None, Some(_)) => Err("Invalid argument combination".to_string()),
        }
    })
}

pub fn google_sign_in() -> Result<GoogleAuthResult, String> {
    let result_str = call_drive("signInWithGoogle", None, None)?;
    let v: Value = serde_json::from_str(&result_str)
        .map_err(|e| format!("Failed to parse sign-in result: {}", e))?;

    if let Some(err) = v["error"].as_str() {
        return Err(err.to_string());
    }

    let sub = v["sub"]
        .as_str()
        .ok_or("Missing sub in sign-in result")?
        .to_string();
    let access_token = v["accessToken"]
        .as_str()
        .ok_or("Missing accessToken in sign-in result")?
        .to_string();

    Ok(GoogleAuthResult {
        sub,
        access_token: nostrblue_protocol::zeroize_string::ZeroizeString(access_token),
    })
}

pub fn list_backups(access_token: &str) -> Result<Vec<(String, String, Option<String>)>, String> {
    let result_str = call_drive("listDriveBackups", Some(access_token), None)?;
    let v: Value = serde_json::from_str(&result_str)
        .map_err(|e| format!("Failed to parse list result: {}", e))?;

    if let Some(err) = v["error"].as_str() {
        return Err(err.to_string());
    }

    let files = v
        .as_array()
        .ok_or("List result is not an array")?;

    let mut entries = Vec::new();
    for file in files {
        let file_id = file["fileId"].as_str().unwrap_or("").to_string();
        let name = file["name"].as_str().unwrap_or("").to_string();
        let modified_time = file["modifiedTime"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if !file_id.is_empty() {
            entries.push((file_id, name, modified_time));
        }
    }
    Ok(entries)
}

pub fn upload_backup(
    access_token: &str,
    npub: &str,
    payload_b64: &str,
) -> Result<(), String> {
    let result_str = call_drive(
        "uploadDriveBackup",
        Some(access_token),
        Some(&format!("{}|{}", npub, payload_b64)),
    )?;
    let v: Value = serde_json::from_str(&result_str)
        .map_err(|e| format!("Failed to parse upload result: {}", e))?;
    if let Some(err) = v["error"].as_str() {
        return Err(err.to_string());
    }
    Ok(())
}

pub fn download_backup(access_token: &str, file_id: &str) -> Result<String, String> {
    let result_str = call_drive("downloadDriveBackup", Some(access_token), Some(file_id))?;
    let v: Value = serde_json::from_str(&result_str)
        .map_err(|e| format!("Failed to parse download result: {}", e))?;
    if let Some(err) = v["error"].as_str() {
        return Err(err.to_string());
    }
    v["payload"]
        .as_str()
        .ok_or("Missing payload in download result".to_string())
        .map(|s| s.to_string())
}

pub fn delete_backup(access_token: &str, file_id: &str) -> Result<(), String> {
    let result_str = call_drive("deleteDriveBackup", Some(access_token), Some(file_id))?;
    let v: Value = serde_json::from_str(&result_str)
        .map_err(|e| format!("Failed to parse delete result: {}", e))?;
    if let Some(err) = v["error"].as_str() {
        return Err(err.to_string());
    }
    Ok(())
}
