use std::{collections::BTreeMap, mem::size_of};

use shell_provider_protocol::{IconData, SearchCategory, SearchResult};
use windows::{
    Win32::{
        Foundation::{PROPERTYKEY, RPC_E_CHANGED_MODE, SIZE},
        Graphics::Gdi::{
            BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
            GetDIBits, GetObjectW, ReleaseDC,
        },
        Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES,
        System::Com::{
            CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
            CoUninitialize,
        },
        UI::Shell::{
            AO_NONE, ApplicationActivationManager, BHID_EnumItems, FOLDERID_AppsFolder,
            IApplicationActivationManager, IEnumShellItems, IShellItem, IShellItem2,
            IShellItemImageFactory, SIIGBF_ICONONLY,
            KF_FLAG_DEFAULT, SHCreateItemInKnownFolder, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
            SHGFI_PIDL, SHGetFileInfoW, SHGetIDListFromObject, SHGetKnownFolderItem,
            SIGDN_NORMALDISPLAY,
        },
        UI::WindowsAndMessaging::DestroyIcon,
    },
    core::{GUID, HSTRING, Interface, PCWSTR, PWSTR},
};

const APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};
const MAX_EXAMINED_APPS: usize = 1024;
const PACKAGED_APPLICATION_LIMIT: usize = 128;

struct Apartment(bool);

impl Apartment {
    fn enter() -> windows::core::Result<Self> {
        // SAFETY: This guard is created and destroyed on the calling thread.
        let status = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if status == RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        status.ok()?;
        Ok(Self(true))
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balances this thread's successful CoInitializeEx.
            unsafe { CoUninitialize() };
        }
    }
}

/// Enumerates packaged launchable entries published by the current Windows session.
pub fn packaged_applications() -> Vec<SearchResult> {
    if !super::file_root_profile().1 {
        return Vec::new();
    }
    read_packaged_applications().unwrap_or_default()
}

fn read_packaged_applications() -> windows::core::Result<Vec<SearchResult>> {
    let _apartment = Apartment::enter()?;
    // SAFETY: The known folder, handler and item interfaces are provided by Shell.
    let folder: IShellItem =
        unsafe { SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) }?;
    let items: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems) }?;
    let mut apps = BTreeMap::new();
    for _ in 0..MAX_EXAMINED_APPS {
        let mut next = [None];
        if unsafe { items.Next(&mut next, None) }.is_err() {
            break;
        }
        let [Some(item)] = next else { break };
        let Ok(properties) = item.cast::<IShellItem2>() else {
            continue;
        };
        let Some(aumid) = unsafe { properties.GetString(&APP_USER_MODEL_ID) }
            .ok()
            .and_then(shell_string)
            .filter(|id| valid_packaged_id(id))
        else {
            continue;
        };
        let Some(title) = unsafe { item.GetDisplayName(SIGDN_NORMALDISPLAY) }
            .ok()
            .and_then(shell_string)
            .filter(|title| !title.trim().is_empty())
        else {
            continue;
        };
        let id = format!("packaged:{}", aumid.to_ascii_lowercase());
        apps.entry(id.clone()).or_insert_with(|| SearchResult {
            id,
            title,
            subtitle: None,
            category: SearchCategory::Application,
            score_milli: 0,
            activation: super::activation(format!("packaged:{aumid}")),
        });
        if apps.len() >= PACKAGED_APPLICATION_LIMIT {
            break;
        }
    }
    Ok(apps.into_values().collect())
}

fn shell_string(pointer: PWSTR) -> Option<String> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: The Shell returned an owned NUL-terminated string allocated by COM.
    unsafe {
        let result = pointer.to_string().ok();
        CoTaskMemFree(Some(pointer.0.cast()));
        result
    }
}

fn valid_packaged_id(aumid: &str) -> bool {
    let Some((family, app)) = aumid.split_once('!') else {
        return false;
    };
    let Some((name, publisher)) = family.rsplit_once('_') else {
        return false;
    };
    let valid_component = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
    };
    aumid.len() <= 130
        && valid_component(name)
        && publisher.len() == 13
        && publisher.bytes().all(|byte| byte.is_ascii_alphanumeric())
        && valid_component(app)
}

pub fn activate_packaged_application(aumid: &str) -> bool {
    if !valid_packaged_id(aumid) {
        return false;
    }
    let Ok(_apartment) = Apartment::enter() else {
        return false;
    };
    // SAFETY: The documented activation manager takes an AUMID and no arguments.
    unsafe {
        CoCreateInstance::<_, IApplicationActivationManager>(
            &ApplicationActivationManager,
            None,
            CLSCTX_ALL,
        )
        .and_then(|manager| {
            manager.ActivateApplication(&HSTRING::from(aumid), PCWSTR::null(), AO_NONE)
        })
        .is_ok()
    }
}

pub fn packaged_application_icon(aumid: &str, edge: u32) -> Option<IconData> {
    if !valid_packaged_id(aumid) {
        return None;
    }
    let _apartment = Apartment::enter().ok()?;
    // SAFETY: The known folder resolves only the validated AUMID. The PIDL and
    // icon returned by Shell are owned by this call and released below.
    unsafe {
        let item: IShellItem =
            SHCreateItemInKnownFolder(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, &HSTRING::from(aumid))
                .ok()?;
        let pidl = SHGetIDListFromObject(&item).ok()?;
        let mut info = SHFILEINFOW::default();
        let found = SHGetFileInfoW(
            PCWSTR(pidl.cast()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_PIDL | SHGFI_ICON | SHGFI_LARGEICON,
        );
        CoTaskMemFree(Some(pidl.cast()));
        if info.hIcon.is_invalid() {
            return None;
        }
        let icon = (found != 0)
            .then(|| super::super::icon::icon_to_rgba(info.hIcon, edge.clamp(1, 256)))
            .flatten();
        let _ = DestroyIcon(info.hIcon);
        icon
    }
}

/// Package icon in the exact size, without a background plate and in the variant
/// for the current theme.
pub(in crate::common) fn packaged_window_icon(aumid: &str, edge: u32) -> Option<IconData> {
    if !valid_packaged_id(aumid) || !(1..=256).contains(&edge) {
        return None;
    }
    let _apartment = Apartment::enter().ok()?;
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: edge as i32,
            biHeight: -(edge as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..BITMAPINFOHEADER::default()
        },
        ..BITMAPINFO::default()
    };
    let mut rgba = vec![0_u8; edge as usize * edge as usize * 4];
    // SAFETY: the known folder resolves only the validated AUMID. The bitmap is
    // owned by this call, and the buffer holds exactly the requested rows.
    let rows = unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemInKnownFolder(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, &HSTRING::from(aumid))
                .ok()?;
        let size = SIZE {
            cx: edge as i32,
            cy: edge as i32,
        };
        let bitmap = factory.GetImage(size, SIIGBF_ICONONLY).ok()?;
        let mut shape = BITMAP::default();
        let read = GetObjectW(
            bitmap.into(),
            size_of::<BITMAP>() as i32,
            Some((&raw mut shape).cast()),
        );
        let rows = if read != 0 && (shape.bmWidth, shape.bmHeight) == (size.cx, size.cy) {
            let dc = GetDC(None);
            let rows = GetDIBits(
                dc,
                bitmap,
                0,
                edge,
                Some(rgba.as_mut_ptr().cast()),
                &mut info,
                DIB_RGB_COLORS,
            );
            ReleaseDC(None, dc);
            rows
        } else {
            0
        };
        let _ = DeleteObject(bitmap.into());
        rows
    };
    if rows != edge as i32 || rgba.chunks_exact(4).all(|pixel| pixel[3] == 0) {
        return None;
    }
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(IconData {
        width: edge,
        height: edge,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_packaged_identity_without_launch_arguments() {
        assert!(valid_packaged_id(
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        ));
        for invalid in [
            "",
            "Win32.App",
            "Package_8wekyb3d8bbwe!App other",
            "Package_8wekyb3d8bbwe!App!Other",
        ] {
            assert!(!activate_packaged_application(invalid));
        }
    }

    #[test]
    #[ignore = "reads the current Windows user's published application entries"]
    fn enumerates_native_packaged_application_entries() {
        let started = std::time::Instant::now();
        let apps = read_packaged_applications().unwrap();
        assert!(!apps.is_empty());
        assert!(apps.iter().all(|app| {
            app.activation
                .id
                .0
                .strip_prefix("packaged:")
                .is_some_and(valid_packaged_id)
        }));
        println!(
            "{} packaged apps in {} ms",
            apps.len(),
            started.elapsed().as_millis()
        );
        let icon = apps
            .iter()
            .filter_map(|app| app.activation.id.0.strip_prefix("packaged:"))
            .find_map(|id| packaged_application_icon(id, 32))
            .expect("a packaged application exposes its icon through the Shell");
        assert!(icon.rgba.chunks_exact(4).any(|pixel| pixel[3] > 0));
    }
}
