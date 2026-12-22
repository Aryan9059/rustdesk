use std::{
    collections::HashMap,
    iter::FromIterator,
    net::IpAddr,
    sync::{Arc, Mutex},
};

use cidr_utils::cidr::IpCidr;
use sciter::Value;

use hbb_common::{
    allow_err,
    config::{LocalConfig, PeerConfig},
    log,
};

#[cfg(not(feature = "flutter"))]
use crate::ui_session_interface::Session;
use crate::{common::get_app_name, ipc, ui_interface::*};

mod cm;
#[cfg(feature = "inline")]
pub mod inline;
pub mod remote;

#[allow(dead_code)]
type Status = (i32, bool, i64, String);

lazy_static::lazy_static! {
    // stupid workaround for https://sciter.com/forums/topic/crash-on-latest-tis-mac-sdk-sometimes/
    static ref STUPID_VALUES: Mutex<Vec<Arc<Vec<Value>>>> = Default::default();
}

#[cfg(not(feature = "flutter"))]
lazy_static::lazy_static! {
    pub static ref CUR_SESSION: Arc<Mutex<Option<Session<remote::SciterHandler>>>> = Default::default();
}

struct UIHostHandler;

pub fn start(args: &mut [String]) {
    #[cfg(target_os = "macos")]
    crate::platform::delegate::show_dock();
    #[cfg(all(target_os = "linux", feature = "inline"))]
    {
        let app_dir = std::env::var("APPDIR").unwrap_or("".to_string());
        let mut so_path = "/usr/share/rustdesk/libsciter-gtk.so".to_owned();
        for (prefix, dir) in [
            ("", "/usr"),
            ("", "/app"),
            (&app_dir, "/usr"),
            (&app_dir, "/app"),
        ]
        .iter()
        {
            let path = format!("{prefix}{dir}/share/rustdesk/libsciter-gtk.so");
            if std::path::Path::new(&path).exists() {
                so_path = path;
                break;
            }
        }
        sciter::set_library(&so_path).ok();
    }
    #[cfg(windows)]
    // Check if there is a sciter.dll nearby.
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let sciter_dll_path = parent.join("sciter.dll");
            if sciter_dll_path.exists() {
                // Try to set the sciter dll.
                let p = sciter_dll_path.to_string_lossy().to_string();
                log::debug!("Found dll:{}, \n {:?}", p, sciter::set_library(&p));
            }
        }
    }
    // https://github.com/c-smile/sciter-sdk/blob/master/include/sciter-x-types.h
    // https://github.com/rustdesk/rustdesk/issues/132#issuecomment-886069737
    #[cfg(windows)]
    allow_err!(sciter::set_options(sciter::RuntimeOptions::GfxLayer(
        sciter::GFX_LAYER::WARP
    )));
    use sciter::SCRIPT_RUNTIME_FEATURES::*;
    allow_err!(sciter::set_options(sciter::RuntimeOptions::ScriptFeatures(
        ALLOW_FILE_IO as u8 | ALLOW_SOCKET_IO as u8 | ALLOW_EVAL as u8 | ALLOW_SYSINFO as u8
    )));
    let mut frame = sciter::WindowBuilder::main_window().create();
    #[cfg(windows)]
    allow_err!(sciter::set_options(sciter::RuntimeOptions::UxTheming(true)));
    frame.set_title(&crate::get_app_name());
    #[cfg(target_os = "macos")]
    crate::platform::delegate::make_menubar(frame.get_host(), args.is_empty());
    #[cfg(windows)]
    crate::platform::try_set_window_foreground(frame.get_hwnd() as _);
    let page;
    if args.len() > 1 && args[0] == "--play" {
        args[0] = "--connect".to_owned();
        let path: std::path::PathBuf = (&args[1]).into();
        let id = path
            .file_stem()
            .map(|p| p.to_str().unwrap_or(""))
            .unwrap_or("")
            .to_owned();
        args[1] = id;
    }
    if args.is_empty() {
        std::thread::spawn(move || check_zombie());
        crate::common::check_software_update();
        frame.event_handler(UI {});
        frame.sciter_handler(UIHostHandler {});
        page = "index.html";
        #[cfg(windows)]
        {
            crate::platform::windows::hide_from_taskbar(frame.get_hwnd() as _);
            if !crate::check_process("--tray", true) {
                allow_err!(crate::run_me(vec!["--tray"]));
            }
        }
        // Start pulse audio local server.
        #[cfg(target_os = "linux")]
        std::thread::spawn(crate::ipc::start_pa);
    } else if args[0] == "--install" {
        frame.event_handler(UI {});
        frame.sciter_handler(UIHostHandler {});
        page = "install.html";
    } else if args[0] == "--connect-ui" {
        frame.event_handler(UI {});
        frame.sciter_handler(UIHostHandler {});
        page = "connect.html";
    } else if args[0] == "--cm" {
        frame.register_behavior("connection-manager", move || {
            Box::new(cm::SciterConnectionManager::new())
        });
        page = "cm.html";
        *cm::HIDE_CM.lock().unwrap() = crate::ipc::get_config("hide_cm")
            .ok()
            .flatten()
            .unwrap_or_default()
            == "true";
    } else if (args[0] == "--connect"
        || args[0] == "--file-transfer"
        || args[0] == "--port-forward"
        || args[0] == "--rdp")
        && args.len() > 1
    {
        #[cfg(windows)]
        {
            let hw = frame.get_host().get_hwnd();
            crate::platform::windows::enable_lowlevel_keyboard(hw as _);
        }
        let mut iter = args.iter();
        let Some(cmd) = iter.next() else {
            log::error!("Failed to get cmd arg");
            return;
        };
        let cmd = cmd.to_owned();
        let Some(id) = iter.next() else {
            log::error!("Failed to get id arg");
            return;
        };
        let id = id.to_owned();
        let pass = iter.next().unwrap_or(&"".to_owned()).clone();
        let args: Vec<String> = iter.map(|x| x.clone()).collect();
        frame.set_title(&id);
        frame.register_behavior("native-remote", move || {
            let handler =
                remote::SciterSession::new(cmd.clone(), id.clone(), pass.clone(), args.clone());
            #[cfg(not(feature = "flutter"))]
            {
                *CUR_SESSION.lock().unwrap() = Some(handler.inner());
            }
            Box::new(handler)
        });
        page = "remote.html";
    } else {
        log::error!("Wrong command: {:?}", args);
        return;
    }
    #[cfg(windows)]
    if !args.is_empty() {
        crate::platform::windows::hide_from_taskbar(frame.get_hwnd() as _);
    }
    #[cfg(feature = "inline")]
    {
        let html = if page == "index.html" {
            inline::get_index()
        } else if page == "cm.html" {
            inline::get_cm()
        } else if page == "install.html" {
            inline::get_install()
        } else if page == "connect.html" {
            inline::get_connect()
        } else {
            inline::get_remote()
        };
        frame.load_html(html.as_bytes(), Some(page));
    }
    #[cfg(not(feature = "inline"))]
    frame.load_file(&format!(
        "file://{}/src/ui/{}",
        std::env::current_dir()
            .map(|c| c.display().to_string())
            .unwrap_or("".to_owned()),
        page
    ));
    let hide_cm = *cm::HIDE_CM.lock().unwrap();
    if !args.is_empty() && args[0] == "--cm" && hide_cm {
        // run_app calls expand(show) + run_loop, we use collapse(hide) + run_loop instead to create a hidden window
        frame.collapse(true);
        frame.run_loop();
        return;
    }
    frame.run_app();
}

struct UI {}

impl UI {
    fn recent_sessions_updated(&self) -> bool {
        recent_sessions_updated()
    }

    fn get_id(&self) -> String {
        ipc::get_id()
    }

    fn temporary_password(&mut self) -> String {
        temporary_password()
    }

    fn update_temporary_password(&self) {
        update_temporary_password()
    }

    fn set_permanent_password(&self, password: String) {
        let _ = set_permanent_password_with_result(password);
    }

    fn is_local_permanent_password_set(&self) -> bool {
        is_local_permanent_password_set()
    }

    fn is_permanent_password_set(&self) -> bool {
        is_permanent_password_set()
    }

    fn get_remote_id(&mut self) -> String {
        LocalConfig::get_remote_id()
    }

    fn set_remote_id(&mut self, id: String) {
        LocalConfig::set_remote_id(&id);
    }

    fn goto_install(&mut self) {
        goto_install();
    }

    fn install_me(&mut self, _options: String, _path: String) {
        install_me(_options, _path, false, false);
    }

    fn update_me(&self, _path: String) {
        update_me(_path);
    }

    fn run_without_install(&self) {
        run_without_install();
    }

    fn show_run_without_install(&self) -> bool {
        show_run_without_install()
    }

    fn get_license(&self) -> String {
        get_license()
    }

    fn get_option(&self, key: String) -> String {
        get_option(key)
    }

    fn get_local_option(&self, key: String) -> String {
        get_local_option(key)
    }

    fn set_local_option(&self, key: String, value: String) {
        set_local_option(key, value);
    }

    fn peer_has_password(&self, id: String) -> bool {
        peer_has_password(id)
    }

    fn forget_password(&self, id: String) {
        forget_password(id)
    }

    fn get_peer_option(&self, id: String, name: String) -> String {
        get_peer_option(id, name)
    }

    fn set_peer_option(&self, id: String, name: String, value: String) {
        set_peer_option(id, name, value)
    }

    fn using_public_server(&self) -> bool {
        crate::using_public_server()
    }

    fn is_incoming_only(&self) -> bool {
        hbb_common::config::is_incoming_only()
    }

    pub fn is_outgoing_only(&self) -> bool {
        hbb_common::config::is_outgoing_only()
    }

    pub fn is_custom_client(&self) -> bool {
        crate::common::is_custom_client()
    }

    pub fn is_disable_settings(&self) -> bool {
        hbb_common::config::is_disable_settings()
    }

    pub fn is_disable_account(&self) -> bool {
        hbb_common::config::is_disable_account()
    }

    pub fn is_disable_installation(&self) -> bool {
        hbb_common::config::is_disable_installation()
    }

    pub fn is_disable_ab(&self) -> bool {
        hbb_common::config::is_disable_ab()
    }

    fn get_options(&self) -> Value {
        let hashmap: HashMap<String, String> =
            serde_json::from_str(&get_options()).unwrap_or_default();
        let mut m = Value::map();
        for (k, v) in hashmap {
            m.set_item(k, v);
        }
        m
    }

    fn is_valid_ip_rule(&self, rule: String) -> bool {
        let Some((address, prefix)) = rule.split_once('/') else {
            return rule.parse::<IpAddr>().is_ok();
        };
        // IpCidr alone also accepts abbreviated IPv4 and dotted masks.
        address.parse::<IpAddr>().is_ok()
            && prefix.parse::<u8>().is_ok()
            && IpCidr::is_ip_cidr(&rule)
    }

    fn test_if_valid_server(&self, host: String, test_with_proxy: bool) -> String {
        test_if_valid_server(host, test_with_proxy)
    }

    fn get_sound_inputs(&self) -> Value {
        Value::from_iter(get_sound_inputs())
    }

    fn set_options(&self, v: Value) {
        let mut m = HashMap::new();
        for (k, v) in v.items() {
            if let Some(k) = k.as_string() {
                if let Some(v) = v.as_string() {
                    if !v.is_empty() {
                        m.insert(k, v);
                    }
                }
            }
        }
        set_options(m);
    }

    fn set_option(&self, key: String, value: String) {
        set_option(key, value);
    }

    fn install_path(&mut self) -> String {
        install_path()
    }

    fn install_options(&self) -> String {
        install_options()
    }

    fn get_socks(&self) -> Value {
        Value::from_iter(get_socks())
    }

    fn set_socks(&self, proxy: String, username: String, password: String) {
        set_socks(proxy, username, password)
    }

    fn is_installed(&self) -> bool {
        is_installed()
    }

    fn get_supported_privacy_mode_impls(&self) -> String {
        serde_json::to_string(&crate::privacy_mode::get_supported_privacy_mode_impl())
            .unwrap_or_default()
    }

    fn is_root(&self) -> bool {
        is_root()
    }

    fn is_release(&self) -> bool {
        #[cfg(not(debug_assertions))]
        return true;
        #[cfg(debug_assertions)]
        return false;
    }

    fn is_share_rdp(&self) -> bool {
        is_share_rdp()
    }

    fn set_share_rdp(&self, _enable: bool) {
        set_share_rdp(_enable);
    }

    fn is_installed_lower_version(&self) -> bool {
        is_installed_lower_version()
    }

    fn closing(&mut self, x: i32, y: i32, w: i32, h: i32) {
        crate::server::input_service::fix_key_down_timeout_at_exit();
        LocalConfig::set_size(x, y, w, h);
    }

    fn get_size(&mut self) -> Value {
        let s = LocalConfig::get_size();
        let mut v = Vec::new();
        v.push(s.0);
        v.push(s.1);
        v.push(s.2);
        v.push(s.3);
        Value::from_iter(v)
    }

    fn get_mouse_time(&self) -> f64 {
        get_mouse_time()
    }

    fn check_mouse_time(&self) {
        check_mouse_time()
    }

    fn get_connect_status(&mut self) -> Value {
        let mut v = Value::array(0);
        let x = get_connect_status();
        v.push(x.status_num);
        v.push(x.key_confirmed);
        v.push(x.id);
        v
    }

    #[inline]
    fn get_peer_value(id: String, p: PeerConfig) -> Value {
        let values = vec![
            id,
            p.info.username.clone(),
            p.info.hostname.clone(),
            p.info.platform.clone(),
            p.options.get("alias").unwrap_or(&"".to_owned()).to_owned(),
        ];
        Value::from_iter(values)
    }

    fn get_peer(&self, id: String) -> Value {
        let c = get_peer(id.clone());
        Self::get_peer_value(id, c)
    }

    fn get_fav(&self) -> Value {
        Value::from_iter(get_fav())
    }

    fn store_fav(&self, fav: Value) {
        let mut tmp = vec![];
        fav.values().for_each(|v| {
            if let Some(v) = v.as_string() {
                if !v.is_empty() {
                    tmp.push(v);
                }
            }
        });
        store_fav(tmp);
    }

    fn get_recent_sessions(&mut self) -> Value {
        // to-do: limit number of recent sessions, and remove old peer file
        let peers: Vec<Value> = PeerConfig::peers(None)
            .drain(..)
            .map(|p| Self::get_peer_value(p.0, p.2))
            .collect();
        Value::from_iter(peers)
    }

    fn get_icon(&mut self) -> String {
        get_icon()
    }

    fn remove_peer(&mut self, id: String) {
        PeerConfig::remove(&id);
    }

    fn remove_discovered(&mut self, id: String) {
        remove_discovered(id);
    }

    fn send_wol(&mut self, id: String) {
        crate::lan::send_wol(id)
    }

    fn new_remote(&mut self, id: String, remote_type: String, force_relay: bool) {
        new_remote(id, remote_type, force_relay)
    }

    fn is_process_trusted(&mut self, _prompt: bool) -> bool {
        is_process_trusted(_prompt)
    }

    fn is_can_screen_recording(&mut self, _prompt: bool) -> bool {
        is_can_screen_recording(_prompt)
    }

    fn is_installed_daemon(&mut self, _prompt: bool) -> bool {
        is_installed_daemon(_prompt)
    }

    fn get_error(&mut self) -> String {
        get_error()
    }

    fn is_login_wayland(&mut self) -> bool {
        is_login_wayland()
    }

    fn current_is_wayland(&mut self) -> bool {
        current_is_wayland()
    }

    fn get_software_update_url(&self) -> String {
        crate::SOFTWARE_UPDATE_URL.lock().unwrap().clone()
    }

    fn get_new_version(&self) -> String {
        get_new_version()
    }

    fn get_version(&self) -> String {
        get_version()
    }

    fn get_fingerprint(&self) -> String {
        get_fingerprint()
    }

    fn get_app_name(&self) -> String {
        get_app_name()
    }

    fn get_software_ext(&self) -> String {
        #[cfg(windows)]
        let p = "exe";
        #[cfg(target_os = "macos")]
        let p = "dmg";
        #[cfg(target_os = "linux")]
        let p = "deb";
        p.to_owned()
    }

    fn get_software_store_path(&self) -> String {
        let mut p = std::env::temp_dir();
        let name = crate::SOFTWARE_UPDATE_URL
            .lock()
            .unwrap()
            .split("/")
            .last()
            .map(|x| x.to_owned())
            .unwrap_or(crate::get_app_name());
        p.push(name);
        format!("{}.{}", p.to_string_lossy(), self.get_software_ext())
    }

    fn create_shortcut(&self, _id: String) {
        #[cfg(windows)]
        create_shortcut(_id)
    }

    fn discover(&self) {
        std::thread::spawn(move || {
            allow_err!(crate::lan::discover());
        });
    }

    fn get_lan_peers(&self) -> String {
        // let peers = get_lan_peers()
        //     .into_iter()
        //     .map(|mut peer| {
        //         (
        //             peer.remove("id").unwrap_or_default(),
        //             peer.remove("username").unwrap_or_default(),
        //             peer.remove("hostname").unwrap_or_default(),
        //             peer.remove("platform").unwrap_or_default(),
        //         )
        //     })
        //     .collect::<Vec<(String, String, String, String)>>();
        serde_json::to_string(&get_lan_peers()).unwrap_or_default()
    }

    fn get_uuid(&self) -> String {
        get_uuid()
    }

    fn open_url(&self, url: String) {
        #[cfg(windows)]
        let p = "explorer";
        #[cfg(target_os = "macos")]
        let p = "open";
        #[cfg(target_os = "linux")]
        let p = if std::path::Path::new("/usr/bin/firefox").exists() {
            "firefox"
        } else {
            "xdg-open"
        };
        allow_err!(std::process::Command::new(p).arg(url).spawn());
    }

    fn change_id(&self, id: String) {
        reset_async_job_status();
        let old_id = self.get_id();
        change_id_shared(id, old_id);
    }

    fn http_request(&self, url: String, method: String, body: Option<String>, header: String) {
        http_request(url, method, body, header)
    }

    fn post_request(&self, url: String, body: String, header: String) {
        post_request(url, body, header)
    }

    fn is_ok_change_id(&self) -> bool {
        hbb_common::machine_uid::get().is_ok()
    }

    fn get_async_job_status(&self) -> String {
        get_async_job_status()
    }

    fn get_http_status(&self, url: String) -> Option<String> {
        get_async_http_status(url)
    }

    fn t(&self, name: String) -> String {
        crate::client::translate(name)
    }

    fn is_xfce(&self) -> bool {
        crate::platform::is_xfce()
    }

    fn get_api_server(&self) -> String {
        get_api_server()
    }

    fn has_hwcodec(&self) -> bool {
        has_hwcodec()
    }

    fn has_vram(&self) -> bool {
        has_vram()
    }

    fn get_langs(&self) -> String {
        get_langs()
    }

    fn video_save_directory(&self, root: bool) -> String {
        video_save_directory(root)
    }

    fn handle_relay_id(&self, id: String) -> String {
        handle_relay_id(&id).to_owned()
    }

    fn get_login_device_info(&self) -> String {
        get_login_device_info_json()
    }

    fn support_remove_wallpaper(&self) -> bool {
        support_remove_wallpaper()
    }

    fn has_valid_2fa(&self) -> bool {
        has_valid_2fa()
    }

    fn generate2fa(&self) -> String {
        generate2fa()
    }

    pub fn verify2fa(&self, code: String) -> bool {
        verify2fa(code)
    }

    fn verify_login(&self, raw: String, id: String) -> bool {
        crate::verify_login(&raw, &id)
    }

    fn generate_2fa_img_src(&self, data: String) -> String {
        let v = qrcode_generator::to_png_to_vec(data, qrcode_generator::QrCodeEcc::Low, 128)
            .unwrap_or_default();
        let s = hbb_common::sodiumoxide::base64::encode(
            v,
            hbb_common::sodiumoxide::base64::Variant::Original,
        );
        format!("data:image/png;base64,{s}")
    }

    pub fn check_hwcodec(&self) {
        check_hwcodec()
    }

    fn is_option_fixed(&self, key: String) -> bool {
        crate::ui_interface::is_option_fixed(&key)
    }

    fn get_builtin_option(&self, key: String) -> String {
        crate::ui_interface::get_builtin_option(&key)
    }

    fn is_remote_modify_enabled_by_control_permissions(&self) -> String {
        match crate::ui_interface::is_remote_modify_enabled_by_control_permissions() {
            Some(true) => "true",
            Some(false) => "false",
            None => "",
        }
        .to_string()
    }
}

impl sciter::EventHandler for UI {
    sciter::dispatch_script_call! {
        fn t(String);
        fn get_api_server();
        fn is_xfce();
        fn using_public_server();
        fn is_custom_client();
        fn is_outgoing_only();
        fn is_incoming_only();
        fn is_disable_settings();
        fn is_disable_account();
        fn is_disable_installation();
        fn is_disable_ab();
        fn get_id();
        fn temporary_password();
        fn update_temporary_password();
        fn set_permanent_password(String);
        fn is_local_permanent_password_set();
        fn is_permanent_password_set();
        fn get_remote_id();
        fn set_remote_id(String);
        fn closing(i32, i32, i32, i32);
        fn get_size();
        fn new_remote(String, String, bool);
        fn send_wol(String);
        fn remove_peer(String);
        fn remove_discovered(String);
        fn get_connect_status();
        fn get_mouse_time();
        fn check_mouse_time();
        fn get_recent_sessions();
        fn get_peer(String);
        fn get_fav();
        fn store_fav(Value);
        fn recent_sessions_updated();
        fn get_icon();
        fn install_me(String, String);
        fn is_installed();
        fn get_supported_privacy_mode_impls();
        fn is_root();
        fn is_release();
        fn set_socks(String, String, String);
        fn get_socks();
        fn is_share_rdp();
        fn set_share_rdp(bool);
        fn is_installed_lower_version();
        fn install_path();
        fn install_options();
        fn goto_install();
        fn is_process_trusted(bool);
        fn is_can_screen_recording(bool);
        fn is_installed_daemon(bool);
        fn get_error();
        fn is_login_wayland();
        fn current_is_wayland();
        fn get_options();
        fn get_option(String);
        fn get_local_option(String);
        fn set_local_option(String, String);
        fn get_peer_option(String, String);
        fn peer_has_password(String);
        fn forget_password(String);
        fn set_peer_option(String, String, String);
        fn get_license();
        fn is_valid_ip_rule(String);
        fn test_if_valid_server(String, bool);
        fn get_sound_inputs();
        fn set_options(Value);
        fn set_option(String, String);
        fn get_software_update_url();
        fn get_new_version();
        fn get_version();
        fn get_fingerprint();
        fn update_me(String);
        fn show_run_without_install();
        fn run_without_install();
        fn get_app_name();
        fn get_software_store_path();
        fn get_software_ext();
        fn open_url(String);
        fn change_id(String);
        fn get_async_job_status();
        fn post_request(String, String, String);
        fn is_ok_change_id();
        fn create_shortcut(String);
        fn discover();
        fn get_lan_peers();
        fn get_uuid();
        fn has_hwcodec();
        fn has_vram();
        fn get_langs();
        fn video_save_directory(bool);
        fn handle_relay_id(String);
        fn get_login_device_info();
        fn support_remove_wallpaper();
        fn has_valid_2fa();
        fn generate2fa();
        fn generate_2fa_img_src(String);
        fn verify2fa(String);
        fn check_hwcodec();
        fn verify_login(String, String);
        fn is_option_fixed(String);
        fn get_builtin_option(String);
        fn is_remote_modify_enabled_by_control_permissions();
    }
}

impl sciter::host::HostHandler for UIHostHandler {
    fn on_graphics_critical_failure(&mut self) {
        log::error!("Critical rendering error: e.g. DirectX gfx driver error. Most probably bad gfx drivers.");
    }
}

#[cfg(not(target_os = "linux"))]
fn get_sound_inputs() -> Vec<String> {
    let mut out = Vec::new();
    use cpal::traits::{DeviceTrait, HostTrait};
    let host = cpal::default_host();
    if let Ok(devices) = host.devices() {
        for device in devices {
            if device.default_input_config().is_err() {
                continue;
            }
            if let Ok(name) = device.name() {
                out.push(name);
            }
        }
    }
    out
}

#[cfg(target_os = "linux")]
fn get_sound_inputs() -> Vec<String> {
    crate::platform::linux::get_pa_sources()
        .drain(..)
        .map(|x| x.1)
        .collect()
}

// sacrifice some memory
pub fn value_crash_workaround(values: &[Value]) -> Arc<Vec<Value>> {
    let persist = Arc::new(values.to_vec());
    STUPID_VALUES.lock().unwrap().push(persist.clone());
    persist
}

pub fn get_icon() -> String {
    // 128x128
    #[cfg(target_os = "macos")]
    // 128x128 on 160x160 canvas, then shrink to 128, mac looks better with padding
    {
        "data:image/png;base64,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".into()
    }
    #[cfg(not(target_os = "macos"))] // 128x128 no padding
    {
        "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAIAAAACACAYAAADDPmHLAABgS0lEQVR42u39d5xm2Vnfi36ftXZ4Q8Wuro7T05OTwoxmRjNIM4pIJIExGGFjgo3MgcPhmHuEfT7H1xcsi0Pw9bG54Av2Bfwx+JgkCZAQIEB5lNOMNLEn9PR0jtWV37D3Xms994+131DVVd09QmDuudR8aqr6rf2+O6xnPfH3/B5h7Osd73iHeec73xkA/tN/+k/fEQjfoqqvA24QEauq/P/Kl/K1u1ZB/sbfr4igqk6Qw4p+XKz8yY/9yI/96eZ1vfTeNi3+r/zKr7zBJOanBHlDkiYURUHlKgRBBLaUAXkxj0gAHf7Y8oJEviYP5GsqTH9JeYrPTa/myVzl5ymjRyXDz0/ShDzLqaoqiMqHeq73c2//n9/+CVU1IqKbTyGAvPvd7zbf/d3f7X/5P/7yv0iS5OeTJKHb7aqqhon2hJmfn5dd87uZmZmhkedgLr1wK3bbizcAxhJQEB9fCYI1Zig4gx1rEcTYwYuXLoSMi+3Wy2XEYo1Bw+UuaIuvsNWiKF49Qa9w3rCFrhj7hwYl4De8qICvf7GAk4C4AGLqv+qWQhLw+BAXXwOURY/lpSXOnD/PhQvntdfrBURsu92mKAotesU/f/vb3/4Lqiq1EIw+761vfat9z3ve43/p//1L/9vk5OS/6fV6wTmn7Wbb3nrTrdx6263Mzs7S6fZYurjA6voqZVmNPURb72jBytY3j4BNckwAFRdvMEBqkuFxRgwGg8rYym96mtbYSx/wJYtiUQmIGKxus83strITF3LsfR5QDfVp9NLjdfS7qsePH7PpcI+A+g1qtAJwtQoXRwglQbdQtfU/vYKogChBHc2sweTEJHM7Zmk02pxfOM+hp5/iyJEX6Jd9Z621eZ7LqVOn/h/v+Kl3/Ltv+qZvkj//8z8vNizTr/zKr7whyZKPOu+8epUdMzvMfa+8j4MHD3Lo0FN86MMf5pGvfJkzZ06zvLJCURXYJCXFjh6mMWQ2IwE0iVcsNiWXFKwitZnIkjyq5ySqsdxm0YSIIFYwNiWTWhBsFIzMZiAgttYYBnKTx/MmUTOkJiUxSXxOSS0Kg/eO73yz6aHKpl0cRn8rQ4nXWiJc3N9OHZWPJhEXDy1cCQQ0KIT4culLRAPU611pwPsqrqAqqlofE8+pqpSuREWj5vJCoRXqq6hZXPzcwpUYjZKnTsmylNZUm/379nPP3Xfzpjd+AzfedCOHn3uOR7/yKIsri8EmVlHMFz7/hR/9zd/8zfe9+tWv7n7mM59ZB9T+6q/+alqF6t15lu/t9/s6P7vTPvDgg+yYnuFXf/1X+Zmf+1k+8vGPc/r4Cda66zhfETRg1CCqqAaUQNCAYCAEAoEQAorBIqjWr2nAiKnVYUBVESyiEDS+5oMiGDQEFCV+ikGCDD9Dg8bPqR/kwEYbTLweia/74FEUoya+b3D82Ps01L8HRX38iULpSqpQDRdLfXy9clW8Nz94L1TBEYKPdtlHjeF8RfDxuKBK5So0+Pg5QXFB4zFB6+9AWf978Nmld4TBay7gQsC5ElUfPztApyxYXFrg6NGjfO7zn+ehhx4i+MADr3qAHTt2sHBhQda76zQaDdPIGy8/fPjw0z3fq+Zm5vqLi4ul/cZv+cbvyLLs/9bv98NEc8Lef//9zE7P8q9/7l/zn3/jv9Dtd2g0J2hmGcYYjDUYEcSmJMZE59AKYgyJTbGD3WwEY5Oo5hGMja+nNq3fH3d5fC1BTPwcjMHaNPoCVuLuthYr9TEmbllrLFYsGDDG1MelQ4dUTDyfEoXFGhs1j8adLFpfZ6h/V4mCZoSgAacu/n1wDAYMVKHCiKkVihAM+OAwtdMpavDiCcHVxwkqgidgpD63CEE9KooxBgngTdwoRgSCYMTgUYSAqMHUnxOIx0h9jAggSpZlpCZlbXmNhz79CVZXV/jGN30jWTPj7Jmz0i/6Ojk1ObO6vmqeefKZhen56WLX3K6uEZHvtNYqil53/XUcOHAt/+U3/wvvfs97aOQZWZIRQr2jx3ZPqL+VwWvhkl02OIaxf/sQanupyOA1jU5S3H0Br2G4O4G4A8Z3K3HHDNT2wIEsQ8nQ0Q0K9e9lKPDBEdQjMuY6eB3+LjJwrhxlKEE0HhsUQRFRXKjiZ0r9PhFC8CAhvqZxMQIa/bj6fUJAhs6FDhdtcH1iBEOI1y6KEUUH56m/4/EgMnoGXhVXP9/BGmVZSpLl/Nbv/Ba//Xu/zU3X38x1B64jhECapnrwwMG7kyy5v+pXd5RluTsR5L6yKKXVaplbbr6Fp55+it/+nd8mNenoBlXwkmGGXo2gwUNtk+N9K14DiSS1AxOP8SYhHYRBolFIxEZbaAeLp2NOlUbbKWa4W506LDY6PyHu7korTBCsSaKgGPBBKT2kNosn9COHr3DxQRqBRCwqYCTBBw+AC56gfuTYKoQw8u4rX+GCIiTxGkJU/aX3iNihPxA0UDqPYsAN7L8SfPQPBqcofRR8fFzbIjh8CFEbOShRysoNBZUg9EOFkUCaj6IEDRsjiypEwxkI/Obv/Bavec1ruPmWmzl26hhlWcrs3OyuVrt1Y+WqVSNmOVHVa7337N+zX2amZ/iN3/xNzpw5S3uiRRjEUapbhkcy+FPtTKlC7aAO36djDpcIeFWS4SXHOEZVh+o53q+SyMjLVgJV8GQmrXd2fGuowycJoCo4u4yZ8gSTYwcXZQZRVbwwxVDVf0uMQYm71yKjqKHWEqijVkJYFAnRiXQurnZeb2RFcT7Um2G0Qx0OQjRD4gMOP9jI0V8IAU8gBEFVELV43DA01JDEEGEgyzZldbni1CGHVbt1qAEEH8iznBPHjvLBD36Qt/3g25ienpYLCxdot9p5atOdVaiuU9FTCZAB7Nq5i5WVFb708Jeih6ubI3AdhT0SX6lQ0sGxItE5wcZIQEEk4NWj41pBHR5LqqYWGMUFT2bTWoIYHmMHnrkVgjoUG21hALFCpQ6CkiYJqyvrpLd8jh/58b+HJ4meshjAkmCHqkDGYsCoXqXOpthLQlhzSVgrQ+FQiLaYeoFrqZTx0HRzzCrUfsAlebTRwZfEuSVCwBGYZIqPf/kh/tU/+gxtuwtHFc0N45tlEMtGn+ILX/oC/+Dv/wPmZue4sHABa60gNBTdJSoHk0HWbGJ6gnPnz3H65EnSZKRWB+m/qN7N2I6OOzeqar1UGmuhCN7hE0sylkwL3qE2i6rU1g6RJvFBhLitKl9hbDowkyhK4Utymw81jKC44FAX6PTW2JEY9kzfUmtj2SbpKduE6S8+1adX9VfZ8O8Xf5ZWTG55B2YCo5N4dfTr8FQ0bLgnryFqXoHEJhw/fpyLSxeZmpoa+EqqqDVqmsBsMkgrZjZjZX2VxbVVsGb7W9LRbogKzAxSQUjtwFmxY3ZdRwk2rR2n2skbahpRHIEUM5Zc8ThNSKN3BhaCeoIGUrEEN9D/oEEo+gUq8fylwqaE13+HLzOWSpJNT3FgBN0WyYitM46h9l7zJIsm0xeoHXuvXqK0MWJYWVmh2+2SpVn0oQarImqNmHYySGAGCfRdn7KqojJUHT746Nx4gljMmA3WEAhWsToyA947QmKwAdTEXVoFhzUJxo8SN149KWnUNBa8r7A2q8OgeF4fXAw3B86SFSpfwiDp4xWx4IKjcAWWJIZruNGFy0g9b71IZiz9V9vcqPoGiv4Ku3z8mFAveDJmUvymxbZjApAO1XU8zm2hqbReoXhdadKM9xNq52csg6n1Oo1fnveesirJ0mxz9SYH8mQ8V63qh6mXS+81bHDokNGOH3r+Eh9CIDpVQy/cVzhjyeuihYjgvSdJkg1pOK8OI9nQF4hawMY4Xhn6DGUoY/w8OIcoIXiSpEkqU1RS1bZ+kEqKyZnonIU6VyBjtteOFWKyq97fuknRx+eWbFq4Wk3Vz3S0Zwe/JWMp9WQLFTAQsKgjU9uIdY46hB2vMWm9TptlVAfPUy7RMybZeLBA8FQKiUlGC1G7+05dVO869hnqYey1aJc9iUmHvoEA3ju8TYdaIBBwwZGaJIZGVvDBI+JJ6loBBvAllc0QsYgfqf3Sl2QmrQtHOtxFvfICffWIibUDY1ISSckkJ5FsWLsocDgcEmLCxwGZCIY6nTyS3lG9Y7gYVcw61gs7qACYWpvIcLFdvafDMG7K6k9xA8GsTeHIkdyuRhjPlVsbE19ubD3rZ+/G6wyb6xRh64pmMlZiqktTEILD2yTexpgZ0OAJ1mLGo4HgKSWQMYjtBYKjNEncS/VCaqhw1pITq3RiJKZaxZBiBkECzpdIkkezUp9bfUnfpjRMgo0qBDFQBo8GIRSOdtrmmac/y//68z8BQVFjSZKENMtotHIm2w2mp6fZu3MfB/Zex75dB5ifOkDL7EAQCkpciLl4K6ZeRNlkDoYbZ7gkMUdoxktWY5vP1g/YD98nQ0MQX/N4PIEEgxt6S2YYeQ0Ew0gMh7MsIxFLNTDFtfUK9fpsrmyqgvj4rHULvygZP17HbnUo98oGLRBUo50ecwZV3TBxM7j1EBxqUqSOJgZaINh8+NpA2LD5KKivj7M2jU6jRtsPnn4lmCCoq3ChwrY8UzMNmKwo+gusL3tW14thUkbHItdBjsLYh8laML1D2HfNHm69+UZedusruOXgS9mZX4Ng6dPD1SnfiCvQbX1/vapYIrkkCpD60aeY2iOQoVCMBCCg9WsxBWWxaY6xZuNOH97spbvfD5z1bWrjQwEoXJ9K48lEqxi/D1ZpuNgDM5BG/2PgDNaevoWhOic4KjFkslEzFGLITYp4Razg1VOFKpqcWuoCHoeQSIbrB0pX4aVgZj5n164W1942y8Eb55mZanLwmj2cWH+C//3f/BHJusWbBB1s2jr/jihidORWOVg+rSwcPcNXPn2G9018ir3XtHjZnS/nwXse5KXX38uU2UGfHmUoxgThq4eUbPeabhAks+FvghkzJ0qCIU9zZNwi1c5fqW6TM1D/WYjZ3G2QTcngw0UV76uYuwc0ONTkyOb4onYGZRM6xQWPNXYsWaT17rYb3h80RHsb0/5DU2BrEIeI4LyyutbFZB327W9z+107uP3l+7nh1j3s27ObnDYpOQYhZ5qlcoHCKeViGy5eh5hYOo7lFMWbEm8qksQRbIHJu9h2n6ztMEZRDyef6fLCU5/jg3/6OW65bQ9veM3reP0938h88xp69ClCf+R4/neDuQlZmqI2VhBtMEPRGWEWNgmAL3E6qr9sqwFQGaANhs5d9PBlQwYQVcrgyE0SwT01piOoH2bvtM7eoYFCPfmYFpDg8VKhg7QuYFODU0e/A945ZvYm3Pu6/dz/6uu4456D7GjspEEbRejRYalaYGH5HGfPn+bi4kWePvZkLCkXCVP5HGnDRi0jBpU6Mx48ZenRMlCuF4SFgirpoM1VTGsZO9EjSxR1wpNfPMtjD7+L9974Ab7h69/EN7/mW9ndPMA6HXyoMMb+VSP8amdSCUNzUOKxSGZIEqhCIFNDIIbBsln9S0wKmeDqEvTWkXByicc4dgnVOIZigzPo8GKjcAy8dfWUwZPVjtqw+OMrXGJI6x2PiVLZR2im0ZR0VkuwFTfdNsMb3nIn9z1wC/t37qbBBB5lNVzgqTOPc+j5L/PMkcMcO3acC+cX6axBUYAJkGfQnFambEqjkWIQXBVwpeDLlDxp0poY+C+Boiooe56iV1Ku9nFmjWJigXRqkXyiwiCcObzGrz33Xv7iwx/mO7/12/nGB7+dtpmio2t1NdB8DeCmOua3aR3LuAhFq38bOIQJJZhYetbapgcUr260tqMiKa7ONFzua5QICiGGYX4sEeELfNLAbJIsQXF1rG90ZLE0VASRGCqGesfX4Z4dcwitiXWD5ZWKPFNedt8u3vL37uSuV9/IhJklIaOky+NnH+bzj3+SL375YY69cJq1RQhltCpJGj9nIosaZHXN863feQvf+y3/gJ7r4b1jfbXP6sUuK6sdThy/yNGn11hZrOgsBxrpFK1mwGlB2WvR601SdXfSXVmjyC6SzJ0nn+7RQDj7/Bq/+Eu/xUc+8TH+8Vv/Mffd+gB9KspQRLO3LYZ44MePStBhFBgDoS5Mae1464Ycwuj/o/qLNWkNhqkICFVdVgfZ5Pwp+BKhiQsuru12PkCsrMV68kZtEKK3bdJNWkAgVFQ2I9NRwkcghlImJ0M2OISFCA2bYFXorFdgurzygWv4jn/4ddx5301YMpSEXljn0Wc+z0c/+REe/soTLC2A9ZAlQjMRpBW9Xe/BeyjWU6TKWV90pMkU1+zczRo9LBa7PyKSoh/s6bs+J86c5umvnOKRz53m6HM9tMhot5o0mgVl1aDVz+mtT9E9tYvuwgJ2/iz5VI88CE89fIp/eehn+eZveZAf/I4fYqa1h05YwxitQzzBUw2i6VqFe/yYJnVbOoGySXSktviXuo3WKtYGvEKhAXw50u1ju78KbvhCcGHbIkSyJcBxbKE1OJwk5CKXhIQ+VHiTkwxVfv26OrxkY6YADI5uP+DLkpfcO8/3/tCbuO+Bl+JRPIZAyWPPfJL3/tmf8OhXDlOuQW5hIrVI0xNEcSWUCzm61qLqtjBVG0KKSEqxdBEbGiSkBPpDFeoJOFwEbFpl34FrueHA9bzxWzs8f+gon/rQ8zzyuQX6nYxms0GWWrIspVmmdNZbrJ+YxrUukO89T2u6wvcNf/ieT/H4Y0/zo//kh7jvlteypEsxlheLJ2xY1I1plnGVb+pFHmgDvyXaVYbHOgSPio8lRQ3gi0uy0gIRJBKqDXWCywpArGc7fI24GasoxstTTyUpKTq049RomQqHGIsZvh6ziSWOzNRVQDGsLffZd7DF9/7Ya/nmv3MvCTkd7TIhLY6efYbfff+7+eynn6DsQCMR2k0BG9Dg6a3kFBcn0dVpxLdIbYNWZklbhixLIryMirPnTvDBR97Lam8VMQlZ3mJmepbdO3cyO72TSSao8KyEPorltjvu4I47buO5bz/Cn733YR55aJWECZrNBGsTJLHkDUNnrUXv8AzF3Clau5eZnjIcfXaBn/zpf8MPfM9TvPUt30cPKLWPlQFyebDvyzrmNwgupqI31A6ktuRjXvyYvqgoaoUes5RG/MiCbEIzR79NNvoENYrYBXdlDTCEWY1l8GK2r8QxSA+Pa4goaZUIOXZDModQEtIGRVfwUvCW79vHD/xP97F7xy5WwllSk2DF8Psfei/ved8HWD4XaCWGVg4kAe+V7rkJyvNTaG+KLGmQNzOajRTbSEmTBBMMQoJ3MDWxg898+lN8+ktfhipeilrIU5iaTNm1aze333YLr7jzZdx+x01MSIsVlnHOceC6nfzo21/PI298nPf+n4c59USTyXYDaRgSk5AklqSb0L3QZG31Ao0Dp2hNB1zX8Gu//n6eO36MH/vBH6fVaNAN3ejvUFLRr735DMUBFZ6KCACrNhR+RmIwcN8qAkUNDzF1laGBEDA2bCwChFE10IUKDWV0UOu18sHjx4tEWzmBTl188xANM1ro6CRWdWLHbDQFQAgV3pq42z1IGqV4ZaHH9bdnvO0nb+S+B66nYJnj1Tkm0jZnFxb5rd/6MA9/5gw50M4MagNqoLPQoHdyHvoTNPKcxnRKo5mT2BTF4LqCJIasAc3pEplYp3tsndRmJFkRXV8DBCUEWFuuWDx/kse+cpL3vvejXH/TTl7/hrt41WvvYrrRYjGcIqhw6517+PF/m/Onv/ssn37XKqITSKakZEyalCSBzuoeeoebhL3HaezqMplYPvyBRzl75qf4Zz/+T9i5c471sIaYQKBfP+KAUuGH+VY/XsGvy+oDr74CevhLik8Gpw2sOIyELVV/qQEN1ciXGMDNQ0mb9pU1gASlDAGDkIhe4vlXoUJsI5qCQa5YIh6w8gVqc3IjlF3wWvEN/6jJ9/yv+5iZEM6Gw6DCZJrx8JOH+K3//EUWjpe089jIQRIoOwnrR+dwaztoZBmNmZS0kZHaBqEvFNbTmutxx+sSbrgl48CdGdfvmeeLTz3Bb/zyE6Rq6K4niDN1DR2M9aS5pzmttIHg4YVnF3jmyQ/zgT/5PN/2XffzmtfehlKx4M6RJRl/9/sOcO0dx/n9/9c5OmemaUwJJkAzbyHTglkXeidyXOcU7QMLzEwanvnyaf7lO3+Bt//zv8uNB/exErokxtbdQNHTUQq0Bn2FoTuodUwVs7COYmj94/6OpW2DRMeWQGUdIdgIhfMj1V+Fahg7bMzdbDIZWwpAAAl1NRBDMu5Z2hF+L6Zt01i/GssNoIEgjrVlw67rAt/309Pc88YJeqHHuaKDTVKaVvjgx57kj//rEXwXWo3oqmkCa6farB+fJzMtJiZzskZCIin9boZtllx3f8VdX6/c+uomsztymqQ4DBmrSF5QVVAut+ifvIbE2KEmU1G60kfykmSyRzq9TnOioJ3AhdNr/H/+3Yf5wmef5Lvedhvz85Os+IJlgVvuzvknvyi862cucPrhOdrTEVxok4RWG8Qo3aUDrBQZE9edZWLasHisw8//9Lv5p//yjdxy425WQx+Mi8uqVQ2iGyCpxqqpGhG+CliJobXbUGeuYueVKkkahSKojRJeew9VqDaig8KmhpcrRQEhhLoLJkQYl2lgqb342h8QFIKjL4ZcTEwaepAEEMPaQsld35zxgz8/yfy+jAvrRUTiGkNilQ+87wgf+t3TpCIkCWAU74WlJ2epluZotRs0Ggl5mlN2LVWj4M5v7vHgdyVce0dOkkTl1qXixNllzp9cp7PS58SzS1gLpRfa7RZ5IyORFNVAGQLOt5EKivMl3fMV/XyFfNcijZ09GhPw5U+e4cizF/je/+U2bnvZHtb6JT26NGdTvu//6fiDnzvP0x+aZXLG1kV0S6PRQETprO1m5VnD5I2naE0KvYsVv/jTH+JHf+oVHLhpmrV+n5ghl9hIE8Zj9UG5blQKdkQUtgwQB4MGQIRKhdxGyHgEfsSqZKEOxp28MA7IktrB91vWM4Y+gNdAUYcVop7SV2QmjUIwrFLWWSlfUCYN8rpM6cqYwv22t6f83X82QShg8UIPsfEmmpMpH3rX83zkXedo5BGdKwn0e5alJ3ci/RkmpzLS3KIuoVco1z+4ypv/B8MNd2UUhaEfKnwHnnt0ga986jynnuvSXfFUJSQJ2Aa4vpBWTZozOSaN6j5VRTQmulo+p6ocvV6T/rEZivMrNPZfYGq+oLvk+LWffoLv/rEe97x+D+urJetlnySx/N1/BX+UneKJP95NezrWNhKTELImrUlB1neyfMjCradpTlb0lwO/9rNf5m0/9RJ2H5ig23FYa0YQ+BCifzIACNUVx1i61RpmKRuhAHXzgpQxReyDRzWlRFFfXtreVqdnyuBwvrq8E0iN6x+pjZi8cWKHHS8bohcg+Aqf5rgeJC3H9/77lK/71hZrCyVqFGMFXxmabeHjf3SCj/3eBRoNid0wCfRWEhae3EXKJM2plDRP6K0Lk/Nd3vhjnle+JcWosnS+pNG2HHt2hY//4RmOPdUFhTSFJBOydlSnVQU3PyDYtXUuPu/xa23ylmBsbKEyxmCTnDRNybKUskrodxqsH56gXD3P1IFFQgG/9wvPU1Yld79xD+vLJUUl2FJ4y08klOV5nv3T3bSnY1uaNQkmsTQnMvzaLMuHgNtO0Zx09C4G/tv/8TQ/+JM3055qUPX6BJE6DKzjODXgRzlCrb3rIWJomGq2aI3yRXyNVvZUogRXbtnhrIBXIanb0YIPW3ImDPMA3vsNdiLCtkqczUlliNAaQe3w9Pt9dlyT8AM/b7jx/pRzpwpMUl93oeTthMc+vcRD77pAltVtWgn0ljIuPDFPlrTJm4bEpHSX4IYH13nLP1fmr0tZueiwFrIGPPS+83zy/RdRB41cMKnGZ1dCfzGFytJZg9d+Z8YD31Jy7FCHQx9b4qk/nUX6k6TN2N6tESlJmmYYsSRJRdKD7vn9XOw0mLnhDM228r7/eAI1yq13T+N60XL3+pZv/HGH653nuU/Mkzb9oHUYYxOaLUXXJll+Zm8UgqnAxZMVv/tLz/MP3n4daI39F0bdIYPN5RVvRiCyUOMEMAFRj/dlTO2qieCrEH93odoIAfNjdRxVgu8DjSg8l0EqxBJs8DjvLmn+cOpRsRHKNIYUESOUqxVv+pHA9a9ssHCyQ5JbgouhR5pazp/o8tHfPVfLzGjnn398ntQ0yHKDqqHb8dz/vR3e9CMBDZaLpwqyhuCD8kf/+TxPf3qNRhtMKpAoRcfQOT1BsTSBljloQr9X0bvQpbPumJyD1/2g48DdJ/nYL07Tu7CPRtPH8nNdvrZisDaHpgERums7WXpWmLjuLGI8C+fXuK5oUFWxlatygck8Y+edJ3jiIUdSzqNSl8tqbdBoZ/j1KZaecdiXnMeknr03GqqyiE6bjOEB6xSp1/icjYyg9Bjo+xpIpmEIlVcPJot9E4Rso933Y+FgnbyLbWiCC1XdvCvbm4BhL17YhGEIJV5yvNgNTqHa2Pv7lb8oeOmbFK+Cln6I4Ve1BONpTcPCMjSaUPaFM4/PkEqDvBGbPavS8fofXeHV3+dZW0xBK6wVel342LvOcfjhkvZklGAVZfVYm86JWdA2eZ6QT8amz0AnlpSLkm5H6XWF3TcnvPknT/GBn1ujc/p60pZg1WwEcpqENE2ZnFGWz++if7biO3+2y8FbZ1lbLbEG1CuNyZQnPrvA596/SmO3ozg7TZ6M4SYR1CQ0W47O6iynH+/zpn+6xqu/ZY6iH0apOjZ0caAhtsHFRtToWAfxqPfosFtqYCIEW+rQKdycCBoggHxwSCiviuEkuYQdI4xhHwcn9yWlTcnEjopCFSQ5PPFxz/EnKvbdmlF0q9psCVXlyFtwwysSFs9VFA4uPDWFlG3yCRMzVV5wVcXcDT36axmuKKN2sXDqWJfnHy1ptUGN4gth6ZkdlMuzNNoZWZZEVLG1iAZSk+JciGbLRW1TXYTpuQle9cPn+dC/BXoHcWkZHawxLWdSqFaa7LzpIm/8CeHAjVP0lvux37CCvCmcfH6dh961HD31vlAWBUZih25QrQGZMUTWUHHPdxbc+807WFv1KI7EbCIg0ZGTbyR2/iAKXvCqEeyqfgzEETeBdWYjW8kYp4EfFIFqrGX0M7YoNWxFliIhqlwdUycb6S1KSvUjBRHApkp/zfC5d5eI6ePLiuAqQlXiXUVZOuavy5m7pm609JYstdFu1v3+RQ++9H6HC30qV+Kqkl63YGaPYe/Nhl4fXNdy7vHdVKuztCczGnmOTWrHSGwN9x5g4CsqV1GVJV5L1pa67Lmuye3ffpKiWkSqiBQSjfbViNJfMczdfo63vPMMu653rC4VVFrSL0tIlIXzfT7y28uUXcX3LStHd8eGWV9Q+JLKF6AlBmFtteQl33mK13+/pb/mqVyBDyVlVVK5ktKVlJWjqkoqX1L6EP9dllRFvPbgSnxV4F0Zn6erCFVBqEpcVVDWKFDxmyuAPtbLN6G11Ou2PoAZHegI49UltwWdkK8oNYwkOQitScujfyEcf9IhORRFoHSBKgT6fU9r0rLjGsPETmjs7tRVsUCJ4kIgSeH5LxjOHy8xRvFVwJdKKoaDdyTYDC4eaUF3ilY7jQwjZkxt+RJCbDtXL4TKEapIoBA930DVFW67L2Pmrhfo9irUS93RbegtCQcfOMGb/sUZ8iZ0VjwheFw/kFhleaHLx357mfUFxRrh4tPziOQ1UFWiIEkkoegsO259yxFe848CZSfFVVGVB+dxLkAVMFVAnEM11PdaUlUOdYpzSuk8IRiCV0qnlPV9BC9UzlAFasINHWJAQ50G3lABHCMhKnwRUUNb+ADDR+nqXnPhChkkX1INmkQ0dhZ0Viyf/i2H2D7eF4RQEFyBrwpUS/bcYJmYhbn9JSbtow4qX0T0bwarZzIOfbRE04rClZS+pFv22XW9Yf5ayKYK8gYYkwywnqNrC4pqDJFc8BTBUfoyfo4rKV2gV5ZkjZSXvLmPzByj3w8U3tFbL7n9uw7zqh+5QFlaOr1IDNGvApoqq4sln/q9dVZPK1kGF56ax7hpGnkyaoBVMMHQXXPc/O3P8+p/VFL0hCKUVEEpfUVROqrgcFLiVAkW+kVFFUqcxvvt+xLnS7wrI1qpqvCuxIeoZQotcFrhnYfgYxPNYOcPcQFb8B1dgTLPDA4IIUT7M3AvxnPIm/mKfEmhIda31dKYEB77i4wjXwqkLcGVkcECb/ClMjNvmd0tTO9VmntX8A5MrFQgNb/Pox9MuXimT2piK7UWnkZDuPYOw+S+ErJ1fBgUPKLJEh/VoAs+xsgawDlM8Bgfd5/4AqMVZb9i7/UpN7zhPP3eGt4VvPKHn+Ouv7dEsQ5aFlhKtHJkWcnyhT4PvavDymnF5nDhyR2EtSmylsHWVVEJ4DysrTlu/47neeB7+7hegroSExwSCrQKGDyJdTz60T4P/e4ayxe6ZA2PhECoPBJ8bLkLkWRCgofgMEERF+sQximmctEc1EWeConPY6vFH1s38RI7v7YQBDOeCtYQtUC5ec23gpQPfQKLJIIvDR//9ejVO5S+D/TV0/NKEGX3jYbGBOy9rYukffBm6MjmLcviCw0e/TOHN4G+U0pv6FWw82DC/tvB7lzEVRU+lBShoAieQonJkBDr3yEolYfKC94b8IbSG7wXKgeqlhvvEw687gVe+0+PcsODPboXk/i+AK6AtAkLJwKffVdJ5yzYJpw7NEO5PEs+kSCSxMypUXqVo7/e4+V//3nueWufspNH4odgKB30ykHHk/KF91Y899nAheOBT/52ydOfrnBOyRqG4AXnovyGAIU39L3BB0G9UAWhH6AISuWikKjGnstLdv4WmluDbiz1b50KdhShRH2B00jZlo73nvmxJpkxIfD1bsgn4cjnGzzyJ2vc+x2OziKYNH56WSitHcL0nnjhO29Z4fyjTdKWDhMi1uQ89cGMa+8s2HOrUPRiF43Nlf23C2sLfY5dWAE3B4nDhwiFCqHOUIeIf/dBKINgtMKKwUuooZEeVwSydsL9P9AnTSpWlwxiy9hmZRIaLTj2pOexDzp8AbYFZx+fpbo4Q2si9iiiSiUFVU9A+tz3Iye56Q19Op2kBn/E5F7wQtoQumvwyB9XLJ5W8qno9ZcdePzDnpNPem76OsuemxO8KGU5CLw8gqEIdahQgQ7LxaC+OcRibEtzNwYGqkKJ18vUAoa101pKJFR4Y1AM6TjIfKwEPHpfNex+y1qGT/7XBgfv7jK9M9YITB2Diii7rofuKsy/pMPFo+vo+gQkAaNCkhvWz07yyB8v8cZdStr0+Crm86d3wrV3QvfiAhc+N0EqaYQCD9PSDLmHQiijdyzgxNfJtjAinxAITiLeVmKhzaYx9HnmU/Ds5yLolAROfWWKammKiYkEY2zsnxBHsWZJpzs88D+eZP9dFcWqYMSNavACWRsWT8KX/xiqPhQdw4kv58zfXDKzxxNyWLkAX/pjz/x1npvuM+w4EPAuhp7DEG68XTREHGS1FcRri5KvRyhqrKcEuQJn5gaOvIgodeMe/6aM0yXN7ApJrnTPZHzs1y1qYsbT+fixRRHV6dwBaE7DrpdepBhHqhqLSMqxL7V47IMR9GlkdL5d18DNr6mYvO00Ra8uXdc+QAij5hZc3TWtUUbEDzh2Rg9xUPcQhTSD9WV4+P3wzCchy8GVwskvzVItTtNuZ9Hm23g9/dWEqYPLfP3/doxrXlZRLlHb71ELYJrB8S/D598dNfTq+YxjX5yid7HFiS9OcfRLTfodIZskOpfPwxf+IPDYX0BnOdY5ZMyOy7jT64eA4m0XX2tIf1VHSerHaHu2zQTWTF4bltb3KUwaSRg302eaS1vnQ4DGJDz9kQYH7+xx17cG1ldHOSVfwsQ8zKyAu9mxdGyZlZPTtBsG4w02E4rVJs88VNCcrbj1AXDRryO1MH8t3PGWDo/2zrD6/O6YJAomwj59idNIoVp5hnD1zQ1XEtPoNFIoHRx/GJ5/BKoO5FOwfi7j3FOTGNeiOREX3wiESuh1leted5Z7v3+BNI+CI3a0eWweT/LYR+DkY5A14fxzGeefnSDPU2wjboq1UwlrZ1NmDxbsurGkMa34Ao4/CheOwPX3wIGXxessXI0pqv2lLIxoAS7ZuMPFF4KvogpOm3Un9hWqgX3fp/LVptY1QUKFA7xJyTf0eG3NuysG0izlk79ZseemkrnroOjCoIs7GJjdD1UBB1+xyqELln7ZIk1TUCFLDYvH2zz90CpiAjfeVzdkV/Fh7z4Ir/yHSzzyO8rCM7vIpgISYp47GKVwULmxQtqAnkfiNdiYbebUc3D8MVg+DUkz2vsLzzZYPjJNmuZkrYTEpCRW6HUFm/d5xQ+c5dY3dygL6Hbi56mPzlujCb0VePIjsHQm9i0cf6TB6ukWzWaKJBK7ocTTaAuubLDwrGX1ZMbOm7rsuN7TnI7+waGH4MJxuPVBSNtQlvW5NJqA4W73lzroDolmcLDgGkmtylBeBSx8O0Lx4KJkmYgMHmahx9PGY1XjLIfuxZQP/6fAW/7vjmYz2jVTA2BMAtP7oCgD+1+xytHPpqiJNXKTCMalnD3UIs87hL5y/ddBYqOXLgZ27INX//AyX/79wInP7SCxSewHVGLlMq135mDXh1g36azA4gm48AKsnY/XkU1CZ9Gw8PQU/eUmeSMhyyIBpQtKb82z87YV7v3eC+y8wdNbjddgBLReGJvB+Wfg6c/UeanKcOTzLYr1Jq22QY2pibJGOeA0sZg2FJXh9KOWhaMFu19SMLc/oB7OPQPrF+Geb4OkERtaJRBzCGFrSiYH+FA7TiIb6QWuZAJEaxrbMGoV3PCm4PAaMz8iMl5FusQkaIBmO+HEY57P/rfAa38wOmiuvi7xkDZgdi/4uyq6iyucOzRNUpODpLml329y4jFFbZfOunLDvTC1A6oyPvh2S3jVP15l/x0FT35ghu4pOH1I8IWSt0bquKqgvw69ReiuQNmHJINsAoo14cIzTdZOtkESGu2ULEkiA1pHSFsdXvpdy9zx5nWsgf5i3etaq90kj7vz8GfgzDPxnCtnM04/2STVjFY7GWNXc2MwcEFN5DzLU6EynmqtwQufS1ne32P3TRUze+Hal9XPsxiZL6pIA+fQIZdJzARGtBZbAT+uJAARFRwp3SSMLeglH+TwPqA2Q0Q2km6HMQqcmhK10cx48sMwsaPPnd828G5HhaasBfMHoXygR2/dsnZiCpvHRE8jM3TXc04+IuA79NeU/bfBrhsi3NsXkWjx+lcVTB84xyPvzXAlnDs6IngcFs1M5L2SFDILnSXD8qGMtbMtpEzJmpY8SzHGUBWx6LLv7lVe/q2LTB/wVL2466yJ/ogxkCWwcBKOfAH6a3XU8ETO4gtNGnlKkidjiZdNjGFhVBFOEELSAFPi1yxV13LgjorrXhkFtSwZAshFwToQFzOWShId7Jo0arv+wzK4KyOC1IfoOAz1iV4a9w9almrallBrAtlCGyiQGoNzlof/KCVvV9z6mqidIj16fUwG+24BX61z6AMJ3QutWgiERiOlXIdjX4A9L+tS9AILx2DnjTC1JzqGRTd+t+dLOhcNSycS2rMByUMM5zQumu9YOsuWzkJKfy3FakrWMNgpS6opvm9xJrDjpjVuffMK+19S4EP0ysdBUTaLWuSFJ+HsYbAJ9NYNpx9t0V9LaDRSkiTZOv0aNsK4EVARqkLxznPjg11e8Z0VO3ZDWURtZ2QM5FubWx8E8Y5CTQSZ+HL7lnIfiasJlzMBUnPQ+y1CC7OVNlDwBU4EZ1MyLMNb3hSS5HlKr6d86Q9Akoqb7gEfNqolY+Hal4DoCk/+CfQuNLFNxTghb6b0C+Xkw5PsuL6Pu6FgfRkabZjeHR1K76KqX18ynH60jc0VYwZ9iYMkUbzdPBVaTVuDnDPoZpA7dt62xnWvWeGaO4oIMF2N9z1ojLV1N/uFw3D6aSh70c84+3TOxecaqLWxo8jYjVQsutG/Gix8ECgqKHsVOw52ufPb+tx4d0ACFCsRaGu5lPpNleGwCFy5PfHgWHuwGSC+5TIaoArV1unCsP2UDanzBZXJhoCRZCM3ESYIeZawtqg88j7B+JJr7qrhcLU61Ug7zLUvV5LGMo+9r2T91DRpHlNaaZbhfMXi4SarZ1N23NRjZq+ntx4dOpMNMBMSvfdUhgRO4yMNIsxNKPuWLDNMzJXsvmOZa+/qM3Nd3EVFd8ByGu/dJFGOFs/A2WdhfSlmODvLhnNPNOkuJaRNG+cemGjbt1p0Je72IEpVBYquY2LOcde3dbj59Z68AZ3OGALfjYXPOorjrdbuBFeYXjKOFNNApdVlNIBGAXBj9f4thWAruj0dpIQtQRKCRJ6tMTpjLJYsDyydUR7+04yiKjnw8pgEGWAXfF3N3H8rtL+/y5ffq5x7Zoo8M2QCxmZUrQLfTzj35QkuPu/Ysb+ivaeiNak0GpA3omNlgq21TIRzqY3YBdMMzM4Hdhws2Xl9nx3XlTTa0SwV6wPGktrLT+LrnTOwcCx65CaN5uTCEzlLx3MQS2MiibQYA+Jkdymrh6/ZvsvSU/YC7dmCO7++5PbXl7R2xHN3luNmGGcKHKeYHGBYXB12qlyGtjCMM88K3o3R8GwNCh00N28khdDtNMFW2iC4mG+XBG9jzsCMNUGnkkDmWT5leOzPMspuyYGXQXu27nuoL6RYgZnd8Kq39Xj8LxzHPjmBrxqkOVjJ6GcOk3pCL+XcoQyedaQTjsaUctdbCu78lgusnksp+lGoMhvTss0dnsZkIM11GFZVfeivjHIEUj+fqoCVU7B0OqauxUZtde5wwvKRJq6w2AbYJCEZ6LwNc7Ak1utNpLKt+hAKz8R8xUu/oeSW15S0ZqFch86F+Pmm5pIcHxckW7CGBmoTcIVdf7WTzzaGgV6HacSxaUBXaRIGAxMcOE9Rs34KMqwnpCYnZCWrZ+CpD2X010uueRnM7alb+Wrb1l8Dk8M931FxzW1LPP6BFueeb5MnKXluIkWycaRZQL0ldCxLi9DtFNywT5mYKyMD4jgMv662+RJcv170JHraSHS4eouwch46i9G8Jia+vnAsYfGFHN9NSXNIW0IicfHHGZMcGlHeOHzlcf248+eu9dz46oKD91Y0pxS/Bt0Lo3zCJWld3W4S2qj2scG2bLP4IrHfwzmHhNo8be0E1vnR+klpjSy121GMhLE+AbMNK5YvIr+NsaiJ3EEGUJNh85L1i/DsRzP6qyX9l8KOa6HVjnrPSIx9eyXsvRV239Tl8Bd6PP1Qi5VTTVCLbeSI9YiUmETJRGNLVQlVd2wn1VnASBw1srEuREHrrkNvGdZX63b7+qF2VgxLx4SVkxllkZHnhqwdUElITVZrS60fhau74j2uD94FGm3l4D0lN7665JrbPZJAsQb9hXrh7fbj5WSLxz2wvoMcxLD24LfnJSu3ZiLephwcop2IW0UQk8bEzxiz7bZhjb2MNxI8Xg3BxLEvCeCxmMzT7xsOf6rB2lLJNS8NzB+IyaGk9g1SjYuTpPCS1yg3vbLD8ce7HP1izvnDGf01Gz0MG8AHqjImfXxZDyarE1vqo+2uyqjeq24Ms3xZp1brB1uuw8pZw9JpS2cxhZCQZ5ZWWzdAsEodNXyiMfnkK0gyZf4Gx4E7Kw7e7ZjcFSdIFetx1xrZtPCy1WSxsXZLRgzGOlb5HBZ3wvaL74bCJFQ1RUzN8LBdHqAejISAr4kMTDYUsnTThVxytm21gdTRQoUzipG6c0QtNolMn2cey+heqFh/WWB1UZnbC5NzMbM2SOOuLkKawI33Kjfe32ftfJ+zz1vOHbasnUlYPSN0l+HoExuTYWEs6TLYXaKxXuB7Qn/VsHoROgsJ3VUIZUJiDY3M1gy4OkThSm2o1Tt8afBOEBvYcU3gmpcXXHePY8f+gMmiMPWXBuSUo1rIBvrfLShdky2m5unYe6JAh213nWeUOIp23aE+DMfvXMYHkJpOXEdPLhQxABZLNUZ2lGznG+gWoJFxQQj1rqmDfyUB47EZrJzOWL8Y2HWzY/1mz/RumNwNUztj2tgSHbH12mnLp+DGr/Pc8jpPb7Hk6U9ET/rCYYOkNbVq3VcpIWYhqz6UXSjWDEVXKHuCKwTFkNiENDHY9ngv3hj62glVEb36JAvMHCjZc7Pj2rsr5m8MZK342b0+aKd+ezYqQW8zsmD7yGqLjSbJQKttjOkHXOQjtt+66OKqmprPXLkW4NUP5+dstOWRnh1jhyGKXMb0b0AOXXbSpq8NdRzbYhuRo+/0YylLxy07b3bMXRuY2AlTc/E7n4ol1ro0QbEOthPVvhhYPw9HvpTWeYCNO2wwQ0pFYp+gEYy1NBuKGBMTR2PPyTvBl4N0cqA169l7u2PP7Y4DL/VM7Qk0WlBW4DtQLNWZQhMrnhse+FYLLFd8adNQysHMBKiGGmBEa70BxD3oDRiQSAd3FVSxvhh2B1+6WFVdjkpQYynrNU62E4SwgVd5e0EYuyitjV2SQLFuOPGljIXDnh0HPTP7AhM7oD0FrR0RUNKajFXHvFmr9wAiljQTTFLPNJQ4Wk7rKV+J1G3aErm+tR54GXz0D3zd6yc2MLEjML3HM3uNY/9LPHPXBybn67lHRYwkunWaWCykZqPyHLfxOjYuedyHHieWdxIxDGzhVvk6kpE0vl55pZIRl2MY31TqRpks0XrSSkHlKxo0rsYEXGb6sdank4QgMowU7HYho24gyuaKLKsDdvoMEoVi1XLqK5bzzygTuzxT+zwTc0pzOoI38xyaE3HXWRvBoJXLmEhszDAOqdJrwHD9M/oDgzZ1Tz4RmNqrTO9z7LnJsfPGwOweZWJHzPU7D0U/ZgkHiyt2o0OnY0xssqn2I5tCPbtpgQXILjM5epCONhl0JNK+qXqKYfm1Tg9uA/oQlatsDbuaKSuDOXkYsGnNRq1DR1GuJAhchTAMBCGPguCdsHw8Zfm4JWtCPutpzsZd2mhFboDWFExOe6bmCjSk4AZDq6MbY/NA0oxgjOaMMrPbM7tfmZgLtHcqUzshb9fRg4vmc5Az0KgoYs5At5mgfhnU3GAklduMvTCbxgFsqsXoGBGrr8vPwqA7uLa1vrzyRW2mgt+qO9irjwmDqyFDHrQJ+5gsV7FDcEpyuahQN+U4zfYzcjYIQgom8s1FKpjTCWunhPMSSFIla0W7+3XfX/LmHy/oLBZDtIykMamU5tGZzBpRY6itnUQfI4JQRgduSI8ncXiIcCme7grDy0f9k5velOkVNlmyiS14bF5HCHXq3AwsZ80TeLmF10Hnt8P7yzGF1hMlggZe1Fcd3iEOTIqKoarZ8AZqzmx3z+NVQ7PdqLWNgoBET9gkoy0SgtBfh7IQuqsxcmhNxR07tMFj+QB1sdI95FaWOoK10f+QsMV8iCugasZ5mJ1e2dKh2zh9Y3GfD8NhofERxaicxIwPQODKnNM1/Z+qXr4cjPLVzDTbgCKOjkd0FF0tCGYskbStMITNk2wuv9V0k24VC9bXM3V9QnASZwZs9rLH7bZsF3b5YSVRN5f1tmuvGlPpdtPnyVaiojqcf7mdAITNneQhOr3DYZ0vhrX+SiRRqnHokqhcto/sqgRBBxGDBTEEsZSbxinZy8nauGaQTd+XkfRBV3OaGGy+iV+nVqdmOz2uG12uMNYqIZcT1vH32o2ZPKebU/QyFiNHp02HjBVjz6+eLBmrymOVoWBIsnqA5otcIlEZTlLfbAaSgZdahUDp/V9CDWwWhBr2Q0SBxqhBag7fkWN0JXt62XjabNJeOsr5bz42eRF3llwuJ2MuFb7xUw1qJ2mtoX0YTVtBbV0gNjjNNlH4j2JHreF24+OwXIjoKTMYeSKXv6GByldVSl/UrGKXvikZnlQjMzhfy4kYQ2fRbzAPvr4QN5ZPEK7Odl7ibo8tgvfQ7ypajo0w2gKWNzYFdgS10q3VsbmK0DVsd426+ZHrppEwWyV94nibwFjdP9QJIMB19UVOGVEqdQTVLWUm2Qhd+CuctrnBPCS1iagRrWMCYDe5AHIVOzeClYWqr3zu/WXMgJqxxd0kAIYR1q5uyh0tlo7wiiJjArDdhYRNJlYv01DLFr7OVlnCsYrfAA3siUWx3mIMa/2L2KuXi+yS7Vu+/ooFgRoKVKfSVCKMK2yhtjdriK0u04ly5PPAl8cwh1uYjZpCmKxe/CED3gA+qKPfCVziS1yV571NOverGEC88fQm5ieCfxGKetNIwMs2hmxXMfqrE4Yw6twYbDmx9U/BYTbQG8iYv2U2lU69RujW/198JS/2MV8FSZQLbltO+b8WrTDUDmHUY1YjJ8KmreXH9PFgkyZi8I1sQ1Quf/kxXaMGGdFR5uhK21b1q58VdRU+0Iv5eKmpYp26y9PEfZWzzf+KtUMYceENer2srSsjUUD8hqR77TvrdkBmfXGrMDAF46GoJptWo84wGTuGLvFfu/GCfx3KRFGcc9vaics+LvlrmqOndSThwxhue0xTMNY5UU9W9JcA6uTFaaRxXRL8xjLnQEA3aC4dmbLtFlg2hpMqV7OLNyWFXqyG8eCqy1DFvtg4QESw1uJcZLf66xyduHVh4Sok17wIQQ36VWxKvfxW3gyiGJOl7Xr3h6OBN0UgkoCVBO/8FYVBh5OJroAHCBqortBxIDWYwhceV8VkRKPdqOfn/XUJgmzv4v+V6tIrnUsuv/AymgRmJX5HptJRily2+cQBG5nX2LHcXe9HjW3B5hZf+W1vWYFKq7rOcxm6+OAjy+Z20miMicdUngMHD/Btf+fb+aav/wZuvfVW0iTd/rnLi1iP7dZW/wpk5MVsaLnMvbFNEumS88deLTFKqBM9/kV4JcMxUqXjiSef4kMf/Sjve//7OXf8LOT1CEqvW7xXI9l0CFs+iuRq8OjGGkIRaDQb/MTbf4If/ic/zM5du1haXqLb6dAre3xt3O5tNtZX8175a7JIcjWvD3a/i8zsRB5gL7HkNKgQhDoBZQe8v1KHvD5C2USV1Ka86utexTd+wzfwEz/+v/Crv/br/NIv/wd85TG5IZThRYUXlwqAbLHzi8CevXv47f/zt7nv/q/j2MkXOPvU2Tjb2tqtkyWyiU5GNp1ncx5ftnmgegXQpGx6/8axfBtLkNtpl83HbH7NbPO6XkYTCJsG9vjh5KCAINbXkC2/oYlQtmgIhSQ2dgSL0GVpZRnVwOzUDP/6HT/F617/Gn7wbT/E4sXFrYUgcIXZwdupHiOEKrBr9y7e+wfv5bprr+OJxx4nzRMym12qG8Mm74UtFnk79X65wo9eQTvoZUrMehWl7s3HbCWYYRvM4+bPHoPHC4Eq9jGNFZodxgQwitRGQDcNjR1VTGNHixBQY2ral4gzFzKWuussPPkY99/3St717nfx3X/vu1laXUJSic65blOv2Kq2VfoyOhZjDp+o0Gq2+I3f+K9ce+BaXjh6lEaexSl246CEcGUn+JIHPW4EdQtBCBv76bdcSN1ioa+mFq5bXItuU4XcvPh++/usE5gRQ0hFn3II1w4UCAViKjAFUOAo6VPQp6AwPfqmT5H0KWyfnunTlx59+vX8wRJMHzEVIiVQYgykecahI89x22238au/9h/j1HQMkozG0Va+wm+T5DPjNWId60gwxhCqwP/0oz/GvXffy/Fjx2g2GtsVzS7rN28H9vlam2n5KpJrl/ssufowmwrwqhQ+4LREw2DfV0AfEYfaisqU9CnpS0EhfYLpo7ZATQGmD/RAeqjpo7aPmj7VUBhKKgq8rYiQ3CgYeaPB4aPP88BrXsPb/ocfIPQ8xpjRtHfVbe8lkZqH3gc/zBmLCL7y7N2/l+/5h9/PiVMnMVmO0wj1Gsf/jUEcqIBU40S8pI48zRbg4K0sghl7kOmmxpmwCVxZjysYwtL9mHkOW6DMwqai0vjxZgyfGS7R+EoQIa3zI4PPrMbsp6uZuYSAoxxlUkwYELaheCqpcOLrPkIHxiMymG5cErYIv4wajInZTasGNKEMCYLHJJbMJxhVVANpYjh15hTf+/0/yB/+4Xs5f2ExxppGazZ1f+XOoMFgIWMMvvJ8/RvfyOTMFKfPnifLksgaM4YwDjpCzagPiLVI3iQTQUOI2Pwx3N1g1YccCnUSZJjUC7FKJzKCPV2SP6lfT8caJqyMePTMILEy5lCZsby+1GszgIzpFul7EcHWnc1VVVIMqNZFRl6P1vOeVBCpajHQoUhKKAgGPHHhvVQIFUZKgnVUOFQcWI+YMMwkKr4eGReZWh0GdYJTizUpVhLEpwRSCqMkPpCQYo2l31ll155refC1D/AHv/fHmDR2BKtezfTwMZcg1NLy4KtfS2+9R4KJrJy6EY+njArozUaLbqfDcy8c5bnnnub06TMsrSxRVeVw8th4l2vYJEyDlGdg2NMQM79bqGPdomAzeM9g8JLKSFtszqwxVvI1G3xWRcQwNTnN7p07ufGmWzl48Dpm53ZQFhXOVZEveIxHkaQaDnYc6aMSH5c+UtLaCkOFkwpn4/RQYz1qSoqyR7/s0Hd9Su+i4lCNg6ttRiNr0cxbJGkDV1VUpCTWk/mASqCUHKeQiCAW+v1VXv3Ag/zB7/8xKfUon6spLCo6HGc62A075uZwfrwEpSOgkgohOLIsx7uKz37qE3zq0w9x5swZuv0+xhqMmNHYuU2T58IWIFHZdIxwZQGQOqwyY3QocSafXqLWR16OwRAIyIZO3IEnp8ATKA994uPMze3gFXfdw4OveQOzM7P0i6LWWLV7N2iotYM6ZZwRXIpDcYhUKCUVFd70oqZIHCu9JRZXFuhXXdIMmu0WE02LSaIyKJxnrXuRi6tnMTSYbE8yP7OLRBtxCJRRkqD1TKOUAshMQggVO3bMRGpbMzC/ZdQCl8sEeu/jVIkxgsGRExM2dXbEqRrNZpvTp07x+3/4bg4feR5jhEYjY67djHN0nCf8JUvM6RUiOKntReUiMXS7OUGWZaRpSiKR03AA9TFiR/aB0eQNUYnAWA3RY3Zx9IxzFSurK3zoox/kS195hL/zLd/OvffeS69Y2zijd6DSpKASpZQq2nmpQApKHMH2MaYkSMHxcydYWDlHc9Iyu7ONZJbF7grFSp+yjARXjUbKzGSTiakmq8sFpy8eZ3FpgYN7r6PdmEG1RymBlEAiYFQp8ZS0Rs0JtakMNSbgypnAzap1AKSnjEZTIu2AhkAjb3Do6Sf5/d9/Dytrq8zOTMdhUWVBr9fDa8A7PzQnfxVfxgjOewTL3j37ue7gAWZnZmi1W0y0J0jTlDyN413SJI0aycYJXcEHfD0qL/hA5RxlVdDv9+l1e3S6Xc6eOcPCwgKlqyiKHu/+w99hcek8b3zDG8ZG7NUOixYUVuvx8DHtq1pRmgKVEmtKuqHD4RPPsNZbYuf8JLbp+eKR53j08DFOLy9TlEWMIbHYPGGu3eama/Zy903XMrdriosXVnjiyOMcvOYW9kztgSoyhwcMWe1ae61qARy0tF9+B20gi75UH+uo9dQMqqBKljd47vBR3vPud1M5x9zMLJ1ewfr6GlXVH+J9hbQuFI0reDvmS5uN7JKETdx0W2VhYiwg4nGuZGpyhpe/9KXs27uPNE1pNpu02i1aEy0mWhO0W22yPCNP82iWrBkSYqhXKldRliW9fo/1zjqd9Q7d9S7rnTVmp2dYXlnh8NGjrC5fJEszPvbRjyJGeOMb3khZFohE79+hqFaIeKS2/ZWUBIlxf18LnjnyBEudC+zeM83p7gU+/IlDnDp/kaRtmJjOaTcn4jAsDfgysL7e4zOHnubhZ17g1S+5ibtvOEhVFTx9+MvYG1/Bzuk9SAHeCKU3pLXRVPEbGjZDkBoVfJnJoS746NZukdAZ0ZMoibUsr6zwp3/+p6jAxMQE62s9llc60bEzrU1pYbMpRTw4hxl65aNR3ybWOpVRdkLYMB9P6xyFqxzzO3fxylfcTbMdGbFtYmm1WszOzA6/W+0WzWaTPM9JbDKafKpSq/qSXq9Hr99jZXmF5WyZJVnCe0/lVpmcnOAlt9zCkWNHuXhxgcmZKT71mc+wZ/c+br/1Ntbc6qgzJEQygiAxXldTIpR4qzx/9GnOXzzJzr3TPLNwhg9+6Uk8jt3XtUlmUpK2xTRBk5qL1imu02BqraJzseAjX3mS88trvOH2m+j1Ak8dfpQ7X9Jiwk5jfYUXQciB6EgaM8Ia1GKxpSJIRhnN6DjBxsFhvkbtDvzbZmL59Oc/w/rqChOTk6yvrbG2vookQio17n+c4Spcin8e3/Px0eklqflBi0oYS6trgMwIpXfMTk9y/z33kCQpwQfyJCfNUxqNBhMTE8zMzDA7O0t7sk2r2cJYs2VmR4PSKlp01jtYsfjg6Rd9Ov0OaZHGIU0i3HTdDTjv6Ha7NBoNPvX5T7DnwG7S1Nbj4B1CwOMo6pZZtMSngQvL5zh68nkmZjPOrC/xoS8+ic08O/ZPkOxISeYs6WSCaRq07oHEge9WVCsGM5GQNSxPHDtOauH+66/nwukVjh59mpfcei/eFyQYKlI8IWYLLaN4e7iS20LChBBqh21st7oAZf1TUBKbcPrMOY4feZ6p6WnKsmR9ZYXUygYyqVQu7ZjhL1kpHnyWaIyUX3rHS8iynLIqyZIMIwYrltSmWGuxicWkhjzLMYm5bL0jz3LKrMQkhiRJSEz8FgQRGYIurj9wkEPPPkOzkdBdWefwc0/z8jtfQb9cxyYBj1LF2Z0IJWU90eLYsWdx2iEkykNfOYzDs2tvm2w+J9udYGcT7IRgU4W8nhBRGnw/I5kMmKZDDexwyleOnGJ+ssXuiTZHT7/Agb3XM9GexxQOkZIKR4nGHsKBe6KeEHRLoJK5IpzYjSgoLJYXjhzFi6XZaNBdX48JmAHCwUrdrF//nsimv41/g17mbxt/xt8lEfquYvfuXeyc24Gr3HCBvEaHrl/2KcuSol9QdkvW1tcoegXBhUvo2NQrrnSsra/R6/QoeyVFUcSxbS7O2dGabNKHQLPZZMfcDioXaLRbHD12jKKIXfrqffQEtA4F1aNJYG19kbPnT9BsZjx/doFzK+tM7cpJd6Rk8wnJzpR0BppTnsmdOQdm93D9zAHmd87QmIds1pDPpzTmExo7c/K28NjR0wTxlFWXk2eOYGzAD5FRVRRYM0qoiAZMkC3BpMl4dOx1M25sxDwjAmWpLF48T7vZwjlHp1dhTHMjN+7AsZPL7/BBGKVsrLpFF0HHauiyoXVHcVyzdy9iBLVxOHKo5+JUZUW/6LO2shbbor2j3Wuz1lijkTeiVjBm6PR656OwFAW9fo/V1VVWllfodruUZYl3fthTRxoLuvM751heXKLRbNDv9Vlbvcjsjim6ftBdEiNvh8OIcn7xHN2qQy4tnju7RJ4bGlMp+ZQhmbbYtpK3A3OTO7lB7mAfB7BkrJqLHG4+w3HzPCEEfC/BrnlaSzmLp3ucW12nlcLphXPccmMfpIUPjqbGYZlmAJfU2Ke4XStBMg5/1UvHggFFrDxZy9rqKsGVTLQanF24iBJI0uhtyCbPcfO4lkuLdDKiQpGNc5AFGS7/4N+IwTtPs5EwMzcTeX400r+oKsEHyrJkrbOGqlK4gm6vS6PZIM9y0iwlSzJsjS6OPXMlrnIUVUHRK+h0O3S7XTqdDr1eL07s1IAxJtKsCrRaLZI0IVSBrJ2zvLzC1Nw0HsVoQILDm5jjtwQWF89jgLWyz0qnT3sqJW1YTDuFlsFkgUazyfVyO3dwF3PsJSVllWVymvTydcr2KXzbkrQt2aTFW+Xc2io3tmdZXV2i112nnTfx4uqw3W948Jfj/kg2FIxD2JgU9zrEXIoxuLICY2g0ckJ1ltQoiTVjvCmbpliYMXoS2dwfH0ZNS0aGHG5DosSxPMtAm/TKQKvZZrI1MbTzwQcKV0SOQxeLacFFYej3+6RJGpNCNsFaO9RwgsSdFfxwt/fKXjQdRfx36SKBdGYzbGIRI5jU0Go2COrJ8pSi8tFHqnMmKhqLRXUdZHV9BW8crp9Qek8rs5gcTCYYAyYJTKaT7GU/O9jLAa4lp8F5ztKjw272cj47Q5GBbQgmlUhW3XHoVKDT79ErCiabQqWKk1EX0ZY4h80CMKqiaUyjblM3H4yNT/OMRqMZhzbbDDVZjDvHCEfHO9KCjLSDjiNsaqWkkTQfMSEuvonaYSOLgmBECZRIkpBlKXmzEQmQukXc8b6Ig5c1xBCuquj2uqQmzutJbHTqrInj5n2I9t0FF30B72JSyI0liDSQJRlJltBoNIbOpLUJwQTSPEOkZnMIiliNU9IkINYT8Kz3StQHSlfggo+CWxNXDZjJBMHW/6Vk5OSkJBgsyYDufNDQmCSkAkVVIMFT9h2lKyO4RMH7sA3J17bVwJGi3lw2KMe+vUKwlslmi0aeDydsJHa06mGLhk5lYzesDMvEydD7iCGm2di/V+f3h5nWGu/vgq93YYvUpnSSDrIu0IPKV5EOJXhMMJjK4Ex0FAMhLv54h9HgoYSIig4aFz8Q4uBMm5KlGVMTUzRbzaFp8eqxYmmlOVmSjJinghBsnEw+ALSkBro+EIJgraHSgNdAroILYJyh63ss2UXWWOIcDVIyllhkjUWWWMSXingBr2jweAUrhtIFjDhETJ3Ii/c5AoDqpkFyl8EDOFfhvdvQ6KF152wIID5gbUqz3SZJDM12i8xYMpvWYVKsTqGCqBmWl4a8Lhv8ijh1ux4rOazzj9pytaZ6HxLixK56MXQ7PbwLZGlGs9UkbaTkNmfZLNPr92LcPuDGo7bhdYi4uSYeJ6b6uPC1x2+NJZVoMtIsZaI9wcz0DGme0it7dFY7dDtd5nfNkTdz0maToJFcY6hF6+YNj5BnDYqlAtPMSI0ghaKVxnmbJYRS6BZrHGk9TU6TLutYEtZY5nme5pw/he/HOUlaAP2A90LSEMqiwNg85kKcxucealpbxsoelyE52dAXsCWcyo/alNMkpdFuo3h27pzn1OmzBJtGOHJNcjdsoRs3O3WmL1aOky2hgLIFCFTHavgSAs3McG6hw8WLS1yz9xryJGdiYoJmo0mWZ6x31un3+1RVNRqWvIEX4FIjaNVupHQzgk0sjbxBu91mYnKCyfZkHNTkXPT8O2scnDhIo9mkmTVQ54cE1DooUEmchDEzs5PnTzzDDEpDEopewHUCYd1hJwyuAUUPztrj9PIOu9hDgmWFVc6707EHoG/wHYdb91RdJRQwPZNQ9Eua2Q6ajRbeK6I2aqEgm4YNXMXUsCvEbFFJG8N0a4J+VbJ//z6OPP9cLI8m5pLEwkZW+TDWobIRyLsZwRM2+C8jwFpAsEmCcwXPH3me22+9FR88M62ZuEgTk3Q7Xbr9LlVZRQcujHU8y2Ug3FrzAAskNiHLMvJGTrvVptVqoaKsLK0QQuDE8ROEEJicmKDVaJKlDQgVTmLThohAiPwH6gO7duwEJ/hKmJvIOLrcpVh3ZKsJSTugmaWUaGPL/DwXswtx6moFvg9VIYRVxa84/IqnWClpGGEiT+lc6LLvwA4aWZPQBRPqAsCYLy9AEepxsy+eJ7CIuLN6ooMiNFs5pgczk21uuOFGnnriCbJGMqRUHZzYjrWbDTGuY3+XTYyYuokTIK5XMkRhOmOQKqXZaPDUU09w150vp9Fo0C/6zEzP0G62ma6zk0VVDEn5hnH8lZKMtX8gVoYho0kNEoS1zlqdJ1jh6acOMTu/g1ajwVR7EoMQVCNuP9S1DKkQFapSmZ3dxdzMDi4un2XPdM7pFcP6ckXeSkgaltSCektZgSvNcNCVhsiPqOuKv1hRnPcUixXdFc/1sy2krPCV59oDNxB8HB5lxnwPHXPew8Zut8uwhG0WAjeAA7jhIhoxNJoNjDG84uUv4/y5C1xcXiVNs7p8PI4W2gjN1AENx9jf9bIddiO1lIiSpY5Gq8nFixf5yIc/wq6/vyvOMDQJUzNTNJtNJtuTONyViRkugwS1WEIIFFVBp9dhaXGJql/xiU9/hrVel9t23cbkxDRJ3sSHgCOgIhu8YDVxLHyWtbj5ppdx6jMnabYTrpvNeW6xx8pCDww0fSDpW2QiIWRCqOcGhwDSc1QrjmrRUy72WT3fZypP2N1MWF3osHvuevbtvg5XBIxPwZt6dHmkv7UDyJW/GoKIy3bAyEaqU2tJ84xWa4I3vO61/NmHP0qn1yHLc0IYMzjjJljYCKDYrq1uc9pApW6ONCRpTjNvMDU5wbPPPcuf/Nmf8JZveQsiQr/sMz09Hf2BNIsq/cW2LNbp4b7r0+/3WVtfY21tje56l09++jM8fegZbrrlRnbN7WKiPRltrY1zlmQ4a1EQEtTEun7VL7jp2pt47oXrOXXuBeZ35XQmU04tVRB6uH4gX7MkEx7biBoIopPo+h637ugtVaxeKEnUcONcSrlegsu4++X3YjWlcgajtmaRNJFivx6efSWWu8sKQKWBUqIh2MCc5Tw2E7JGysHrr+Xbv+2b+cTHH+Ls2fOkqSWxNsb/IkO2SzvgBRewNR1dGOD2dBQoDsJGg8S2qbHkkDMZ7fYkExNdyrLiy498mfVul2/6hjdzzb4DdDtdms0maVYnfsS+KIBJ0EDpS3zl6fV7lEXJwsUFPvPZz/L0M4fYt28/+/buYef8rpq4Irarix1w00s9Dq1mOkkSVByWBg+88jX86YcXWV5c49odGZnAsZWKbsfTXktptBIkB2tTVD1aBap+oLdW0u0GplPDTbM5UgprKxVf94oH2L/7IGU3gKaojwIg3hDi/IwRgbV+NQKg0C8K/IAHUsYBMMJap0PeSGg2Jrn+4HXs/q5dPPboozzx9JOsrKwTfBkdsDoWccNl1WH0L4MpHEMkr25A+sVjRvo5qOK9J0tTsDEz95WvPMGJE6e49xV3cdtttzG/c54sy0iSBCMm1ink6na/qFC6Eld5VldXOHLsCIefO0yn22Xvvmu45sB+DlxzLXkacyAx/2FHg5FD9PzVCvjISo6kuLJitr2Tr3/wG/jgQ3/B8rlV9sw2aM4lnFmtWFmsWF+OJVw13RhK+2h5cytcN5mzu5lQrXtWVyvueem93HX7PVS9gGgDXIIJteCpUPSKjSrf6+XDwAEmsO/70e+WuEwXzi9w+61mY2+ZDCh9DBcWVlBv2L1rJ+2dLd785jdz3/33c/T4Sc6ePUNVlJvOu7l5UK/QA7b5+IB3Ff1+wZnzZzh5/BiLFxdZ6/T40iNf4bnnnmV6dgfT09O08+bVL/7Y6cuyYrWzTq+zTuUqGo0Ge/fsZvee/ezfv59mo0WaNeMoLPX1bdRhl6mnQPnYFSFOY3Uwyal6JfvmDvDNr/8mPvbZj3P+3EkmpnNunkrpacaKcxRVoHIBawxpQ5hILRMJWKesnO9gQs6r7nmQu2+7G1+m4BPwGRJSrE8IwSCasLBwkQEtoKiiWlyBKnYQctUHDQTguWcO8YbXfX2M8+1GdSJ1sv/CwhL9fsm+vTuZmZlmz57d7N+3ty7Tfm179QehYVWWXFxc5vDhZzn09NOcPHmclbVVil5B4SvW19borK99VacWidO/Gq0GOxs7abTazM5MMbdzFxOtSSYnJjE2et3ROXGj4sUQcx6nRlgMvgZqiYGyVzA/ew1vedPf4bEnH+bp559gaWWNNBPmmhG/YPI6qvCear2gU3ggYf/ug9z98vu4Zs/1+L6gPkFcVgufjSbAJ6DKoUPPxfpNIpFTACVIuHoToLXR/fTnPsl3vfV7aDbbkW1a5JKWXGsta+sdnj3cYWZ6itnZKaanp2jk+RCIqVtylcuL6PQcc9I1Ajx37pwjS1/K1MQUu+bmOXHqBMtLy/TLHlVwfynGM8GSGKGRN2lNtJme2cHOuZ1MTU/G6icmhsjBjOyX1BogJKBVnO092AA1C5oArlfRSid59d2v5eab7uDo8Rc4e+Y4S2uL9NZ7VK7EGEOeN5hqTbHzwF5uuPZ69u8+QEpO1Y27XFwWzxUseCF4Q56knDu7wMMPf5E0iWMAvUjEmYar8gFkKAAmNZw7fZ6PfPTDfPdbv4eVlYtYa8eas0ZUpNYISsLi8hIXFxdJs5Q8S7A2HVr9sZaQsc/w9SWETb3XW3UChKHfEAbQdBfoFSVZs8nMznnEJsNavmp5WbzL5b4S2yDPU9rNJlMzM8zO7KDVbGOSMNaQVo1gVjpG5WGTWBX0ICaNx2g6gkkY8GrwVcVcczfzL9tDcccr6PQ79IuSyjusCHmW0Ww0aaWtOAm1DFQ+QUJSL3wC3oKmmGAJTmg0mnz4I+/jwqll2k1Drwwj0N/VJIKsWIzElglVRazwnvf8HvfcczfXHthHt9fFDm6KsTy9xGG3iVGwBvUF3W5v2IQxykyMaRAJG2HVl2HqGtaENyNWtZ4XnDWYm9vJ9MQsZVXgfFXn4reHQIUxxJrf4BAp1qYRY9jIyLOUxFqshLEJPX7r+qpSRwApxlRU3iCax+FbJouz3wNIiLTl3jt84TA2Z9qmzEyYEZeRV4Lz+FLwKkjIEU1qRzMBnw5/r5xhptnm0DPP8Mfvez95JjgXN0qGxY4G5GwhABsoVKN6dS4yWRhrWF1e5hd+4f/gnT/1DiYnp+gVvQiOGDBbM5J+HTRFKhi1NXnXgLlrbKHNGN3alrkA3bpNN2wct6U2HptYyNOEkIPSHmW9dBuSCdmGA2BwtUbrEm0MRVV1BEqScCn/gd3IMCaa1LJZIsGiktdZ1XqmivFgTKyLiIcQUTw6du+qgmga8/uMYvyhAKiBYPGVodVqcuH8Ar/4i79MZ7VLkgpF/RASG6Oh7djczKAZNM3j3Ps0y8Zm7gVMZjj87HP8zM/9LItLy0y3pyNSJoToHIZNPfp+TCC8xiENvp5LOJjZ40ZzCjXUD3jwU8eOGwx5GHzr+HfNmjSYB6g6nF6eCeQCuam/7djvpv4bo2OysWMbBtI6CT0kz78cX4COIeeGI9wUFyzG13PeggXfAGcgpHH3ukb9M4Myi/92GVQNqHLENcdeq49zGbgUdZZQCcGlTE1OcuHMBX7+5/8tx48cJ00Nha8BoA7SPIJisywb9TVuMgGFiOR7d+3lmfwZWhMtVldXNgpBbjh06BD/4if/BT/0j9/Gfa+8n9QmlFVJVdUMVNtRxHCFyO9ryRekfG0pf7bxU7ekcRlYRYXKRGVlxYCvYuv3YFixuLEpE3aMHneTZOlYX3QYJZrEWFLbIs1yqrLk0x/7BL/13/4b584skDcMPVeb5fo0E602jaTB7vndcSao38gklSh6DLhl7/69OtGekJlej4vZIlVZjIYt+KgJzp46zc/87M9w93338vWvfxO33ngTc3NzTDYn/3KDJv47f8k2FECXA0vLZf7ugKpOCopoJMYf5AyGpc8aci1bzHzf7LVo9FYES6/T58LZBZ5//jAPfeyjPPrwY4hAmo0Wf1DCz5tNJlsTTE5NsmffHkIIrK+vl77ywdjoFyRGzBeMmJunpqfCTbfcZJeXltm9azcnTx7fmCYNAUnjBT7yhS/xyBe+xPSOafbu2RtLpltMo/i/6le4EoOIGbkrZsAJaGqYxkALW9k4EOhyAjD4MA+9ToczZ85x8fwqBsjyiCwqBlCwMKI/3zW/m9Sm3HLbLbTaLRURWTi/0C3KIrRaLVFVElF5t/Pu+zSovOxlL+PUsRP4045du3Zx/sIFxsdZa+3JmyzexcrSCiuLK/zt14tQNWaLUThyFRJX/xQDqYVmwwwXfgiiGi6+Yc+uXbQbTfZdc4CX3HEHIQRxpePZ555dERlOMgzJ/Pz8B85eOPvZZqP5KsC/7vVvsB/4iw9ESpU0Z+HCOcqyHDOQWlf8ogcx6J7526/ttcEAKDvAddoBZp+rTFWMURL7oHhVyipsYKGrEXY08gZz87uYbLWYn9/F6177OtI00zRL5egLRzuHjxxeazQaxqvvKloIwH/4D//hgayRPeS9F2ssF85fMJ946BOcPnOKoirpdLt0ul2qqooh4l9hy/f/JXf9ACMgW7DJyWW75zaAOcLmSFkVkWSIYmo3W0w026RZwoED1/La176WmR0zhBBUVfm93/u9Z48eP7qep7lV1RVFD8lb3/pW+573vMf/+3//7//Z9Oz0vyuKIogI/V7fPP744xx+9jBLq0v0+32c94RB74D+7dq+aKox2dgzwRhdzXbRyAZYf9iK1dzU6GxLs9FkdnqWW26/hZe+5KWkWaqqKlma8ed/9ufHP/v5z55vNVuJj7z2F4BHBJB3vOMd8s53vjO8839/57+an5//12mSSlEWaoyhs9bh7LmzcvbMWYqiH3H0f7u0Lz62lMv2vF7SimG2IvncongqdZ9CM2+yZ98e9uzeQ6vd0qBBsjSjKAr92Ec/dvJzn/vcuUarYTUoKtpDOWLEfHoEvHmHGnmnJN///d//tjvuuOPtM7Mzt6RZWjdHyiWjyP7262+IkqnXZlDBHezOqqw4cfzEyic++YkzR144st5sNa2qxiFiRi+Iylcs9pMb5PKbvumb8j//8z+f271v94P3v/L+77rmmmvu2jG3Y+/k5GRee45/u/J/k8PTEFhfWy9Onz3dOXL4yMrzR55fDxq00WjY4IMChaJrwHNGzKfV65cuIe+87777Ji9evHjg4vLFu2xi722329dnabYTpakjy/W3bv/fUIPjndeBH9doNgyKaNCgRnuCXFTVU8CXxcrnbbBHt2RX3XHTjsldrV3XaqG3913/JcB1is4bNS0iF0T2t8/6b67jaSOylKChQHG1zV8QkaMi8iSGJ6k4fuTIkdVtM5q33nrrRC/05hNJrg8abtSg+wTZJSItYi3F/O3T/hvvfhaq2hUj50XlTCAcSUieBy4cPnx4DdD/L1sBFpbCWzaxAAAAAElFTkSuQmCC".into()
    }
}

#[cfg(test)]
mod tests {
    use super::UI;

    #[test]
    fn ip_list_accepts_only_complete_addresses_and_valid_prefixes() {
        let ui = UI {};
        for rule in ["0.0.0.0/0", "::/0", "::ffff:192.0.2.0/120"] {
            assert!(ui.is_valid_ip_rule(rule.into()), "{rule}");
        }
        for rule in ["192", "192/8", "192.0.2.7/33", "2001:db8:::1", "::/129"] {
            assert!(!ui.is_valid_ip_rule(rule.into()), "{rule}");
        }
    }
}
