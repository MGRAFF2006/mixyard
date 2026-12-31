//! The buttons of a sound device, as Linux input devices (evdev). Which one belongs to which device
//! is read from sysfs; only the one that matches is ever opened, and then for Mixyard alone
//! (`EVIOCGRAB`), as the desktop would act on the same press.

use crate::media::Event;
use crate::media::decide::Button;
use log::debug;
use pipeweaver_ipc::commands::ButtonState;
use pipeweaver_shared::DeviceHardware;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::unix::AsyncFd;
use tokio::sync::mpsc::Sender;
use tokio::task::JoinHandle;

// From linux/input-event-codes.h and linux/input.h.
const EV_KEY: u16 = 1;
/// Events that are not keys: wheels, knobs and switches.
const EV_OTHERS: [u16; 3] = [2, 3, 5];
const KEY_PAUSE: u16 = 119;
const KEY_NEXTSONG: u16 = 163;
const KEY_PLAYPAUSE: u16 = 164;
const KEY_PREVIOUSSONG: u16 = 165;
const KEY_STOPCD: u16 = 166;
const KEY_PLAYCD: u16 = 200;
const KEY_PAUSECD: u16 = 201;
const KEY_PLAY: u16 = 207;
/// Q to P: what has these is a keyboard.
const KEYBOARD: std::ops::RangeInclusive<u16> = 16..=25;
const BUS_BLUETOOTH: &str = "0005";
const EVIOCGRAB: u32 = 0x4004_4590;

fn button(key: u16) -> Option<Button> {
    match key {
        KEY_PLAYPAUSE | KEY_PLAYCD | KEY_PLAY => Some(Button::Toggle),
        KEY_PAUSECD | KEY_PAUSE | KEY_STOPCD => Some(Button::Pause),
        KEY_NEXTSONG => Some(Button::Next),
        KEY_PREVIOUSSONG => Some(Button::Previous),
        _ => None,
    }
}

/// Where input devices are.
#[derive(Debug, Clone)]
pub struct Dirs {
    sys: PathBuf,
    dev: PathBuf,
    /// Not the system's, but the audio suite's: a lock stands for the grab.
    #[cfg(feature = "fault-injection")]
    simulated: bool,
}

impl Dirs {
    pub fn system() -> Self {
        // Test only, never in a release: the audio suite has no headset, but a directory with
        // the same files. The keys come from a pipe there, and a lock stands for the grab.
        #[cfg(feature = "fault-injection")]
        if let Some(dir) = std::env::var_os("MIXYARD_FAULT_INPUT").map(PathBuf::from) {
            return Self {
                sys: dir.join("sys"),
                dev: dir.join("dev/input"),
                simulated: true,
            };
        }
        Self {
            sys: "/sys".into(),
            dev: "/dev/input".into(),
            #[cfg(feature = "fault-injection")]
            simulated: false,
        }
    }
}

/// An input device, as sysfs describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    /// `event7`
    event: String,
    /// Its place in sysfs, which no later device has again until the computer restarts.
    pub path: PathBuf,
    name: String,
    phys: String,
    uniq: String,
    bluetooth: bool,
    keys: Vec<u16>,
    /// It has more than keys.
    others: bool,
}

/// The numbers of the bits set in a sysfs bitmap: hexadecimal words, the highest first.
fn bits(text: &str) -> Vec<u16> {
    let words = text.split_whitespace().rev().enumerate();
    let mut found = vec![];
    for (index, word) in words {
        let word = u64::from_str_radix(word, 16).unwrap_or(0);
        let word_bits = usize::BITS as usize;
        let set = (0..word_bits).filter(|bit| word >> bit & 1 == 1);
        found.extend(set.map(|bit| (index * word_bits + bit) as u16));
    }
    found
}

fn describe(dirs: &Dirs, event: &str) -> Option<Input> {
    let link = dirs.sys.join("class/input").join(event);
    let path = link.canonicalize().ok()?;
    let read = |file: &str| {
        let text = fs::read_to_string(path.join("device").join(file));
        text.map(|text| text.trim_end_matches('\n').to_string())
            .unwrap_or_default()
    };
    Some(Input {
        event: event.to_string(),
        name: read("name"),
        phys: read("phys"),
        uniq: read("uniq"),
        bluetooth: read("id/bustype") == BUS_BLUETOOTH,
        keys: bits(&read("capabilities/key")),
        others: (bits(&read("capabilities/ev")).iter()).any(|kind| EV_OTHERS.contains(kind)),
        path,
    })
}

/// Every input device with a button Mixyard handles, keyboards left out. Opens none.
pub fn inputs(dirs: &Dirs) -> Vec<Input> {
    let entries = fs::read_dir(dirs.sys.join("class/input"));
    let names = (entries.into_iter().flatten().flatten())
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with("event"));
    let mut found: Vec<_> = names
        .filter_map(|event| describe(dirs, &event))
        .filter(|input| input.keys.iter().any(|&key| button(key).is_some()))
        .filter(|input| !input.keys.iter().any(|key| KEYBOARD.contains(key)))
        .collect();
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found
}

/// The USB device something in sysfs is part of: what is above its interface (`1-4:1.0`).
fn usb_device(path: &Path) -> Option<PathBuf> {
    let is_interface = |part: &str| {
        part.split_once(':').is_some_and(|(device, interface)| {
            let digits = |text: &str| {
                text.starts_with(|c: char| c.is_ascii_digit())
                    && text.chars().all(|c| c.is_ascii_digit() || ".-".contains(c))
            };
            device.contains('-') && digits(device) && digits(interface)
        })
    };
    let interface = (path.ancestors())
        .filter(|part| (part.file_name().and_then(|name| name.to_str())).is_some_and(is_interface))
        .last()?;
    interface.parent().map(Path::to_path_buf)
}

fn is_address(text: &str) -> bool {
    text.len() == 17
        && (text.split(':')).all(|b| b.len() == 2 && b.chars().all(|c| c.is_ascii_hexdigit()))
}

impl Input {
    /// Whether BlueZ made it for a headset's remote control: `NAME (AVRCP)`, with the address of
    /// the computer's own adapter as `phys`. It always lists the same keys, volume and digits
    /// among them, whatever the headset has.
    fn is_avrcp(&self) -> bool {
        self.bluetooth && self.name.ends_with(" (AVRCP)") && is_address(&self.phys)
    }

    fn belongs_to(&self, hardware: &DeviceHardware, sys: &Path) -> bool {
        if let Some(address) = &hardware.bluetooth_address {
            if !self.bluetooth || !is_address(address) {
                return false;
            }
            // BlueZ leaves it empty for a remote control; other kernel drivers fill it in.
            if !self.uniq.is_empty() {
                return self.uniq.eq_ignore_ascii_case(address);
            }
            let name = hardware.bluetooth_name.as_deref().unwrap_or_default();
            return self.is_avrcp()
                && !name.is_empty()
                && self.name.strip_suffix(" (AVRCP)") == Some(name);
        }
        let Some(sound) = &hardware.sysfs_path else {
            return false;
        };
        let own = self.path.strip_prefix(sys).ok().and_then(usb_device);
        own.is_some() && own == usb_device(Path::new(sound.trim_start_matches('/')))
    }

    /// Nothing the desktop needs is lost when Mixyard takes the device.
    fn only_buttons(&self) -> bool {
        self.is_avrcp() || (!self.others && self.keys.iter().all(|&key| button(key).is_some()))
    }
}

/// The buttons of the device with this `hardware`, among `inputs`. `others` are the other sound
/// devices there are: two headsets of one name cannot be told apart.
pub fn find<'a>(
    dirs: &Dirs,
    hardware: &DeviceHardware,
    others: &[&DeviceHardware],
    inputs: &'a [Input],
) -> Result<&'a Input, ButtonState> {
    let sys = dirs.sys.canonicalize().unwrap_or_else(|_| dirs.sys.clone());
    let own: Vec<_> = (inputs.iter())
        .filter(|input| input.belongs_to(hardware, &sys))
        .collect();
    let [input] = own[..] else {
        return Err(match own.is_empty() {
            true => ButtonState::NotFound,
            false => ButtonState::Ambiguous,
        });
    };
    let elsewhere = |other: &&DeviceHardware| {
        other.bluetooth_address != hardware.bluetooth_address && input.belongs_to(other, &sys)
    };
    if others.iter().any(elsewhere) {
        return Err(ButtonState::Ambiguous);
    }
    if !input.only_buttons() {
        return Err(ButtonState::OtherKeys);
    }
    Ok(input)
}

/// Takes the device for this file alone, or gives it back.
fn grab(dirs: &Dirs, file: &File, on: bool) -> io::Result<()> {
    #[cfg(feature = "fault-injection")]
    if dirs.simulated {
        return lock(file, on);
    }
    let _ = dirs;
    // SAFETY: EVIOCGRAB takes its argument by value; the descriptor is open.
    match unsafe { libc::ioctl(file.as_raw_fd(), EVIOCGRAB as _, libc::c_int::from(on)) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Test only: see [`Dirs::system`].
#[cfg(feature = "fault-injection")]
fn lock(file: &File, on: bool) -> io::Result<()> {
    let operation = if on {
        libc::LOCK_EX | libc::LOCK_NB
    } else {
        libc::LOCK_UN
    };
    // SAFETY: the descriptor is open.
    match unsafe { libc::flock(file.as_raw_fd(), operation) } {
        0 => Ok(()),
        _ => Err(io::Error::from_raw_os_error(libc::EBUSY)),
    }
}

/// Forgets the presses from before the device was Mixyard's alone: the desktop has them too.
fn drain(mut file: &File) {
    let mut buffer = [0u8; 1024];
    while file.read(&mut buffer).is_ok_and(|length| length > 0) {}
}

/// An input device whose events only Mixyard gets, until this is dropped.
pub struct Grabbed {
    dirs: Dirs,
    file: Arc<AsyncFd<File>>,
    reader: JoinHandle<()>,
}

impl Grabbed {
    pub fn new(dirs: &Dirs, input: &Input, events: Sender<Event>) -> Result<Self, ButtonState> {
        let state = |e: io::Error| {
            debug!("[Media] Cannot take {}: {e}", input.path.display());
            match e.raw_os_error() {
                Some(libc::EACCES | libc::EPERM) => ButtonState::NoAccess,
                Some(libc::EBUSY) => ButtonState::Busy,
                _ => ButtonState::NotFound,
            }
        };
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(dirs.dev.join(&input.event))
            .map_err(state)?;
        // Another device may have got the number since it was looked at.
        if describe(dirs, &input.event).as_ref() != Some(input) {
            return Err(ButtonState::NotFound);
        }
        grab(dirs, &file, true).map_err(state)?;
        drain(&file);
        let file = Arc::new(AsyncFd::new(file).map_err(state)?);
        let reader = tokio::spawn(read(file.clone(), input.path.clone(), events));
        Ok(Self {
            dirs: dirs.clone(),
            file,
            reader,
        })
    }
}

impl Grabbed {
    /// Whether the device went away.
    pub fn ended(&self) -> bool {
        self.reader.is_finished()
    }
}

impl Drop for Grabbed {
    fn drop(&mut self) {
        // At once: the reader keeps the file open until its task has ended.
        if let Err(e) = grab(&self.dirs, self.file.get_ref(), false) {
            debug!("[Media] Giving buttons back: {e}");
        }
        self.reader.abort();
    }
}

/// Reports each press until the device goes away.
async fn read(file: Arc<AsyncFd<File>>, path: PathBuf, events: Sender<Event>) {
    const SIZE: usize = size_of::<libc::input_event>();
    let mut buffer = [0u8; 32 * SIZE];
    loop {
        let Ok(mut ready) = file.readable().await else {
            break;
        };
        let length = match ready.try_io(|file| file.get_ref().read(&mut buffer)) {
            Err(_) => continue,
            Ok(Err(e)) if e.kind() == ErrorKind::Interrupted => continue,
            Ok(Ok(length)) if length > 0 => length,
            Ok(_) => break,
        };
        for event in buffer[..length].chunks_exact(SIZE) {
            // SAFETY: the chunk is as long as the struct, which holds only integers.
            let event = unsafe { event.as_ptr().cast::<libc::input_event>().read_unaligned() };
            // 0 is a release and 2 a repetition.
            if event.type_ == EV_KEY && event.value == 1 {
                let pressed = Event::Pressed(path.clone(), button(event.code));
                let _ = events.send(pressed).await;
            }
        }
    }
    let _ = events.send(Event::InputsChanged).await;
}

/// Tells when an input device comes, goes or may be read by others.
pub struct Watch(AsyncFd<File>);

impl Watch {
    pub fn new(dirs: &Dirs) -> io::Result<Self> {
        use std::os::fd::FromRawFd;
        use std::os::unix::ffi::OsStrExt;
        // SAFETY: a new descriptor, owned by the file made from it; the path is a C string.
        let file = unsafe {
            let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            if fd < 0 {
                return Err(io::Error::last_os_error());
            }
            File::from_raw_fd(fd)
        };
        let path = std::ffi::CString::new(dirs.dev.as_os_str().as_bytes())?;
        let mask = libc::IN_CREATE | libc::IN_DELETE | libc::IN_ATTRIB | libc::IN_DELETE_SELF;
        // SAFETY: as above.
        if unsafe { libc::inotify_add_watch(file.as_raw_fd(), path.as_ptr(), mask) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(AsyncFd::new(file)?))
    }

    /// Waits for the next change; false if there will be none, as the directory went away.
    pub async fn changed(&self) -> bool {
        let mut buffer = [0u8; 4096];
        loop {
            let Ok(mut ready) = self.0.readable().await else {
                return false;
            };
            match ready.try_io(|file| file.get_ref().read(&mut buffer)) {
                Err(_) => continue,
                Ok(Ok(length)) if length > 0 => {
                    // The mask is the second number of each event; without a name it is all.
                    let mask = u32::from_ne_bytes(buffer[4..8].try_into().expect("four bytes"));
                    return mask & (libc::IN_DELETE_SELF | libc::IN_IGNORED) == 0;
                }
                Ok(_) => return false,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const PHYS: &str = "0c:9a:3c:11:22:33";
    const ADDRESS: &str = "80:C3:BA:00:00:01";
    const HEADSET_USB: &str = "devices/pci0000:00/0000:00:14.0/usb1/1-4/1-4.2";
    /// Some of the keys BlueZ gives every remote control: digits, Enter, volume, media keys.
    const AVRCP_KEYS: &str = "300 6800000000 e000000000000 10000ffc";
    /// `164` in a sysfs bitmap, and with it `113 114 115`, mute and volume.
    const PLAY: &str = "1000000000 0 0";
    const PLAY_AND_VOLUME: &str = "1000000000 e000000000000 0";

    struct Sysfs(Dirs);

    impl Drop for Sysfs {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(self.0.sys.parent().unwrap());
        }
    }

    impl Sysfs {
        fn new() -> Self {
            let dir =
                std::env::temp_dir().join(format!("mixyard-input-{}", ulid::Ulid::generate()));
            fs::create_dir_all(dir.join("sys/class/input")).unwrap();
            Self(Dirs {
                sys: dir.join("sys"),
                dev: dir.join("dev"),
                #[cfg(feature = "fault-injection")]
                simulated: true,
            })
        }

        fn add(&self, number: u32, at: &str, name: &str, phys: &str, uniq: &str, keys: &str) {
            let input = format!("{at}/input/input{number}");
            let device = self.0.sys.join(&input);
            let event = device.join(format!("event{number}"));
            fs::create_dir_all(&event).unwrap();
            fs::create_dir_all(device.join("id")).unwrap();
            fs::create_dir_all(device.join("capabilities")).unwrap();
            symlink("..", event.join("device")).unwrap();
            let bus = if at.contains("usb") { "0003" } else { "0005" };
            for (file, text) in [
                ("name", name),
                ("phys", phys),
                ("uniq", uniq),
                ("id/bustype", bus),
                ("capabilities/key", keys),
                ("capabilities/ev", "3"),
            ] {
                fs::write(device.join(file), format!("{text}\n")).unwrap();
            }
            let link = self.0.sys.join(format!("class/input/event{number}"));
            symlink(event, link).unwrap();
        }

        fn find(
            &self,
            own: &DeviceHardware,
            others: &[&DeviceHardware],
        ) -> Result<String, ButtonState> {
            let inputs = inputs(&self.0);
            find(&self.0, own, others, &inputs).map(|input| input.event.clone())
        }
    }

    fn bluetooth(address: &str, name: &str) -> DeviceHardware {
        DeviceHardware {
            bluetooth_address: Some(address.into()),
            bluetooth_name: Some(name.into()),
            ..Default::default()
        }
    }

    fn usb(at: &str) -> DeviceHardware {
        DeviceHardware {
            sysfs_path: Some(format!("/{at}:1.0/sound/card2")),
            ..Default::default()
        }
    }

    #[test]
    fn a_sysfs_bitmap_is_read_from_its_end() {
        assert_eq!(bits("3"), [0, 1]);
        assert_eq!(bits(PLAY), [164]);
        assert_eq!(bits(PLAY_AND_VOLUME), [113, 114, 115, 164]);
        assert!(bits("").is_empty());
    }

    #[test]
    fn a_bluetooth_headset_has_the_buttons_with_its_name_or_address() {
        let sysfs = Sysfs::new();
        let headset = bluetooth(ADDRESS, "MOMENTUM 4");
        assert_eq!(sysfs.find(&headset, &[]), Err(ButtonState::NotFound));
        let virt = "devices/virtual";
        sysfs.add(5, virt, "MOMENTUM 4 (AVRCP)", PHYS, "", AVRCP_KEYS);
        sysfs.add(6, virt, "MMX 200 wireless (AVRCP)", PHYS, "", AVRCP_KEYS);
        // The volume keys it lists are BlueZ's, not the headset's.
        assert_eq!(sysfs.find(&headset, &[]), Ok("event5".into()));
        let other = bluetooth("80:C3:BA:00:00:02", "MMX 200 wireless");
        assert_eq!(sysfs.find(&other, &[&headset]), Ok("event6".into()));
        let nameless = bluetooth(ADDRESS, "");
        assert_eq!(sysfs.find(&nameless, &[]), Err(ButtonState::NotFound));
        // Two headsets of one model, of which one has no remote control, or both.
        let twin = bluetooth("80:C3:BA:00:00:03", "MOMENTUM 4");
        assert_eq!(sysfs.find(&headset, &[&twin]), Err(ButtonState::Ambiguous));
        sysfs.add(7, virt, "MOMENTUM 4 (AVRCP)", PHYS, "", AVRCP_KEYS);
        assert_eq!(sysfs.find(&headset, &[]), Err(ButtonState::Ambiguous));
        // One that is known by its address.
        sysfs.add(
            8,
            "devices/virtual/misc/uhid",
            "Buds",
            PHYS,
            "80:c3:ba:00:00:09",
            PLAY,
        );
        let buds = bluetooth("80:C3:BA:00:00:09", "Buds");
        assert_eq!(sysfs.find(&buds, &[]), Ok("event8".into()));
        // The name does not count against an address.
        let at = "devices/virtual/input9";
        sysfs.add(9, at, "Tour (AVRCP)", PHYS, "80:c3:ba:00:00:0a", PLAY);
        let tour = bluetooth("80:C3:BA:00:00:0B", "Tour");
        assert_eq!(sysfs.find(&tour, &[]), Err(ButtonState::NotFound));
        // Nor is nothing an address, for a remote control on USB.
        sysfs.add(10, "devices/usb1/1-1/1-1:1.0", "Remote", "usb", "", PLAY);
        assert_eq!(
            sysfs.find(&bluetooth("", ""), &[]),
            Err(ButtonState::NotFound)
        );
    }

    #[test]
    fn a_name_alone_is_not_a_headset() {
        let sysfs = Sysfs::new();
        let headset = bluetooth(ADDRESS, "MOMENTUM 4");
        sysfs.add(5, "devices/virtual", "MOMENTUM 4", PHYS, "", PLAY);
        sysfs.add(
            6,
            "devices/virtual",
            "MOMENTUM 4 (AVRCP)",
            "py-evdev",
            "",
            PLAY,
        );
        sysfs.add(
            7,
            "devices/usb1/1-1/1-1:1.0",
            "MOMENTUM 4 (AVRCP)",
            PHYS,
            "",
            PLAY,
        );
        assert_eq!(sysfs.find(&headset, &[]), Err(ButtonState::NotFound));
    }

    #[test]
    fn a_usb_headset_has_the_buttons_of_the_same_usb_device() {
        let sysfs = Sysfs::new();
        let hid = |device: &str, interface| format!("{device}:1.{interface}/0003:1395:0025.0007");
        let headset = usb(&format!("{HEADSET_USB}/1-4.2"));
        // Another device on the same hub.
        let neighbour = "devices/pci0000:00/0000:00:14.0/usb1/1-4/1-4.3/1-4.3";
        sysfs.add(3, &hid(neighbour, 0), "Other", "usb", "", PLAY);
        // The headset's keyboard-like part is not looked at.
        let own = format!("{HEADSET_USB}/1-4.2");
        sysfs.add(
            4,
            &hid(&own, 2),
            "Headset Keys",
            "usb",
            "",
            "1000000000 0 3ff0000",
        );
        assert_eq!(sysfs.find(&headset, &[]), Err(ButtonState::NotFound));
        sysfs.add(5, &hid(&own, 3), "Headset", "usb", "", PLAY);
        assert_eq!(sysfs.find(&headset, &[]), Ok("event5".into()));
        // The same card has more than one sound device.
        assert_eq!(sysfs.find(&headset, &[&headset]), Ok("event5".into()));
        sysfs.add(6, &hid(&own, 4), "Headset", "usb", "", PLAY);
        assert_eq!(sysfs.find(&headset, &[]), Err(ButtonState::Ambiguous));
        let onboard = DeviceHardware {
            sysfs_path: Some("/devices/pci0000:00/0000:00:1f.3/sound/card0".into()),
            ..Default::default()
        };
        assert_eq!(sysfs.find(&onboard, &[]), Err(ButtonState::NotFound));
    }

    #[test]
    fn buttons_with_volume_keys_are_left_to_the_desktop() {
        let sysfs = Sysfs::new();
        let own = format!("{HEADSET_USB}/1-4.2");
        let at = format!("{own}:1.3/0003:1395:0025.0007");
        sysfs.add(5, &at, "Headset", "usb", "", PLAY_AND_VOLUME);
        assert_eq!(sysfs.find(&usb(&own), &[]), Err(ButtonState::OtherKeys));
    }
}
