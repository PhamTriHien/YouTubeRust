use dioxus::prelude::*;

fn icon_rem(px: u32) -> String {
    format!("{:.4}rem", (px as f64) / 14.0)
}

#[component]
pub fn IconMenu(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M3 6h18v2H3V6zm0 5h18v2H3v-2zm0 5h18v2H3v-2z" }
        }
    }
}

#[component]
pub fn IconBack(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M20 11H7.83l5.59-5.59L12 4l-8 8 8 8 1.41-1.41L7.83 13H20v-2z" }
        }
    }
}

#[component]
pub fn IconForward(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M12 4l-1.41 1.41L16.17 11H4v2h12.17l-5.58 5.59L12 20l8-8z" }
        }
    }
}

#[component]
pub fn IconSearch(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M15.5 14h-.79l-.28-.27A6.471 6.471 0 0 0 16 9.5 6.5 6.5 0 1 0 9.5 16c1.61 0 3.09-.59 4.23-1.57l.27.28v.79l5 4.99L20.49 19l-4.99-5zm-6 0C7.01 14 5 11.99 5 9.5S7.01 5 9.5 5 14 7.01 14 9.5 11.99 14 9.5 14z" }
        }
    }
}

#[component]
pub fn IconClose(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M19 6.41L17.59 5 12 10.59 6.41 5 5 6.41 10.59 12 5 17.59 6.41 19 12 13.41 17.59 19 19 17.59 13.41 12z" }
        }
    }
}

#[component]
pub fn IconHome(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M10 20v-6h4v6h5v-8h3L12 3 2 12h3v8z" }
        }
    }
}

#[component]
pub fn IconShorts(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M17.77 10.32l-1.2-.5L18 9.06a3.74 3.74 0 0 0-3.5-6.62l-7 3.7a3.74 3.74 0 0 0 .23 6.72l1.2.5L7.5 14.12a3.74 3.74 0 0 0 3.5 6.62l7-3.7a3.74 3.74 0 0 0-.23-6.72zM10 14.65v-5.3L15 12l-5 2.65z" }
        }
    }
}

#[component]
pub fn IconSubscriptions(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M20 8H4V6h16v2zm-2-6H6v2h12V2zm4 10v8c0 1.1-.9 2-2 2H4c-1.1 0-2-.9-2-2v-8c0-1.1.9-2 2-2h16c1.1 0 2 .9 2 2zm-6 4l-6-3.27v6.53L16 16z" }
        }
    }
}

#[component]
pub fn IconHistory(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M13 3a9 9 0 0 0-9 9H1l3.89 3.89.07.14L9 12H6c0-3.87 3.13-7 7-7s7 3.13 7 7-3.13 7-7 7c-1.93 0-3.68-.79-4.94-2.06l-1.42 1.42A8.954 8.954 0 0 0 13 21a9 9 0 0 0 0-18zm-1 5v5l4.28 2.54.72-1.21-3.5-2.08V8H12z" }
        }
    }
}

#[component]
pub fn IconPlaylists(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M3 10h11v2H3v-2zm0-4h11v2H3V6zm0 8h7v2H3v-2zm13-1v8l6-4-6-4z" }
        }
    }
}

#[component]
pub fn IconWatchLater(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M12 2C6.5 2 2 6.5 2 12s4.5 10 10 10 10-4.5 10-10S17.5 2 12 2zm0 18c-4.41 0-8-3.59-8-8s3.59-8 8-8 8 3.59 8 8-3.59 8-8 8zm.5-13H11v6l5.2 3.2.8-1.3-4.5-2.7V7z" }
        }
    }
}

#[component]
pub fn IconLiked(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M1 21h4V9H1v12zm22-11c0-1.1-.9-2-2-2h-6.31l.95-4.57.03-.32c0-.41-.17-.79-.44-1.06L14.17 1 7.59 7.59C7.22 7.95 7 8.45 7 9v10c0 1.1.9 2 2 2h9c.83 0 1.54-.5 1.84-1.22l3.02-7.05c.09-.23.14-.47.14-.73v-2z" }
        }
    }
}

#[component]
pub fn IconDownloads(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M5 20h14v-2H5v2zM19 9h-4V3H9v6H5l7 7 7-7z" }
        }
    }
}

#[component]
pub fn IconSettings(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M19.14 12.94c.04-.31.06-.63.06-.94s-.02-.63-.06-.94l2.03-1.58a.49.49 0 0 0 .12-.61l-1.92-3.32a.488.488 0 0 0-.59-.22l-2.39.96c-.5-.38-1.03-.7-1.62-.94l-.36-2.54a.484.484 0 0 0-.48-.41h-3.84c-.24 0-.43.17-.47.41l-.36 2.54c-.59.24-1.13.57-1.62.94l-2.39-.96a.488.488 0 0 0-.59.22L2.74 8.87a.47.47 0 0 0 .12.61l2.03 1.58c-.04.31-.06.63-.06.94s.02.63.06.94l-2.03 1.58a.49.49 0 0 0-.12.61l1.92 3.32c.12.22.37.29.59.22l2.39-.96c.5.38 1.03.7 1.62.94l.36 2.54c.05.24.24.41.48.41h3.84c.24 0 .44-.17.47-.41l.36-2.54c.59-.24 1.13-.56 1.62-.94l2.39.96c.22.08.47 0 .59-.22l1.92-3.32a.47.47 0 0 0-.12-.61l-2.01-1.58zM12 15.6c-1.98 0-3.6-1.62-3.6-3.6s1.62-3.6 3.6-3.6 3.6 1.62 3.6 3.6-1.62 3.6-3.6 3.6z" }
        }
    }
}

#[component]
pub fn IconQueue(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M15 6H3v2h12V6zm0 4H3v2h12v-2zM3 16h8v-2H3v2zM17 6v8.18c-.31-.11-.65-.18-1-.18-1.66 0-3 1.34-3 3s1.34 3 3 3 3-1.34 3-3V8h3V6h-5z" }
        }
    }
}

#[component]
pub fn IconBell(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M12 22c1.1 0 2-.9 2-2h-4a2 2 0 0 0 2 2zm6-6v-5c0-3.07-1.64-5.64-4.5-6.32V4c0-.83-.67-1.5-1.5-1.5s-1.5.67-1.5 1.5v.68C7.63 5.36 6 7.92 6 11v5l-2 2v1h16v-1l-2-2z" }
        }
    }
}

#[component]
pub fn IconVerified(#[props(default = 14)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M12 2C6.5 2 2 6.5 2 12s4.5 10 10 10 10-4.5 10-10S17.5 2 12 2zm-2 15l-5-5 1.41-1.41L10 14.17l7.59-7.59L19 8l-9 9z" }
        }
    }
}

#[component]
pub fn IconMoreVert(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M12 8c1.1 0 2-.9 2-2s-.9-2-2-2-2 .9-2 2 .9 2 2 2zm0 2c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2zm0 6c-1.1 0-2 .9-2 2s.9 2 2 2 2-.9 2-2-.9-2-2-2z" }
        }
    }
}

#[component]
pub fn IconPlay(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M8 5v14l11-7z" }
        }
    }
}

#[component]
pub fn IconPause(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M6 19h4V5H6v14zm8-14v14h4V5h-4z" }
        }
    }
}

#[component]
pub fn IconPrev(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M6 6h2v12H6zm3.5 6l8.5 6V6z" }
        }
    }
}

#[component]
pub fn IconNext(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M6 18l8.5-6L6 6v12zM16 6v12h2V6h-2z" }
        }
    }
}

#[component]
pub fn IconVolumeHigh(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M3 9v6h4l5 5V4L7 9H3zm13.5 3c0-1.77-1.02-3.29-2.5-4.03v8.05c1.48-.73 2.5-2.25 2.5-4.02zM14 3.23v2.06c2.89.86 5 3.54 5 6.71s-2.11 5.85-5 6.71v2.06c4.01-.91 7-4.49 7-8.77s-2.99-7.86-7-8.77z" }
        }
    }
}

#[component]
pub fn IconVolumeMute(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M16.5 12c0-1.77-1.02-3.29-2.5-4.03v2.21l2.45 2.45c.03-.2.05-.41.05-.63zm2.5 0c0 .94-.2 1.82-.54 2.64l1.51 1.51A8.796 8.796 0 0 0 21 12c0-4.28-2.99-7.86-7-8.77v2.06c2.89.86 5 3.54 5 6.71zM4.27 3L3 4.27 7.73 9H3v6h4l5 5v-6.73l4.25 4.25c-.67.52-1.42.93-2.25 1.18v2.06a8.99 8.99 0 0 0 3.69-1.81L19.73 21 21 19.73l-9-9L4.27 3zM12 4L9.91 6.09 12 8.18V4z" }
        }
    }
}

#[component]
pub fn IconCaptions(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M19 4H5a2 2 0 0 0-2 2v12a2 2 0 0 0 2 2h14c1.1 0 2-.9 2-2V6c0-1.1-.9-2-2-2zm-8 7H9.5v-.5h-2v3h2V13H11v1c0 .55-.45 1-1 1H7c-.55 0-1-.45-1-1v-4c0-.55.45-1 1-1h3c.55 0 1 .45 1 1v1zm7 0h-1.5v-.5h-2v3h2V13H18v1c0 .55-.45 1-1 1h-3c-.55 0-1-.45-1-1v-4c0-.55.45-1 1-1h3c.55 0 1 .45 1 1v1z" }
        }
    }
}

#[component]
pub fn IconMiniPlayer(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M19 11h-8v6h8v-6zm4 8V4.98C23 3.88 22.1 3 21 3H3c-1.1 0-2 .88-2 1.98V19c0 1.1.9 2 2 2h18c1.1 0 2-.9 2-2zm-2 .02H3V4.97h18v14.05z" }
        }
    }
}

#[component]
pub fn IconTheater(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M19 6H5c-1.1 0-2 .9-2 2v8c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2V8c0-1.1-.9-2-2-2zm0 10H5V8h14v8z" }
        }
    }
}

#[component]
pub fn IconFullscreen(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M7 14H5v5h5v-2H7v-3zm-2-4h2V7h3V5H5v5zm12 7h-3v2h5v-5h-2v3zM14 5v2h3v3h2V5h-5z" }
        }
    }
}

#[component]
pub fn IconFullscreenExit(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M5 16h3v3h2v-5H5v2zm3-8H5v2h5V5H8v3zm6 11h2v-3h3v-2h-5v5zm2-11V5h-2v5h5V8h-3z" }
        }
    }
}

#[component]
pub fn IconLoop(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M12 4V1L8 5l4 4V6c3.31 0 6 2.69 6 6 0 1.01-.25 1.97-.7 2.8l1.46 1.46A7.93 7.93 0 0 0 20 12c0-4.42-3.58-8-8-8zm0 14c-3.31 0-6-2.69-6-6 0-1.01.25-1.97.7-2.8L5.24 7.74A7.93 7.93 0 0 0 4 12c0 4.42 3.58 8 8 8v3l4-4-4-4v3z" }
        }
    }
}

#[component]
pub fn IconShuffle(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M10.59 9.17L5.41 4 4 5.41l5.17 5.17 1.42-1.41zM14.5 4l2.04 2.04L4 18.59 5.41 20 17.96 7.46 20 9.5V4h-5.5zm.33 9.41l-1.41 1.41 3.13 3.13L14.5 20H20v-5.5l-2.04 2.04-3.13-3.13z" }
        }
    }
}

#[component]
pub fn IconRepeat(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M7 7h10v3l4-4-4-4v3H5v6h2V7zm10 10H7v-3l-4 4 4 4v-3h12v-6h-2v4z" }
        }
    }
}

#[component]
pub fn IconRepeatOne(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M7 7h10v3l4-4-4-4v3H5v6h2V7zm10 10H7v-3l-4 4 4 4v-3h12v-6h-2v4zm-4-2V9h-1l-2 1v1h1.5v4H13z" }
        }
    }
}

#[component]
pub fn IconThumbUp(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M1 21h4V9H1v12zm22-11c0-1.1-.9-2-2-2h-6.31l.95-4.57.03-.32c0-.41-.17-.79-.44-1.06L14.17 1 7.59 7.59C7.22 7.95 7 8.45 7 9v10c0 1.1.9 2 2 2h9c.83 0 1.54-.5 1.84-1.22l3.02-7.05c.09-.23.14-.47.14-.73v-2z" }
        }
    }
}

#[component]
pub fn IconThumbDown(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M15 3H6c-.83 0-1.54.5-1.84 1.22l-3.02 7.05c-.09.23-.14.47-.14.73v2c0 1.1.9 2 2 2h6.31l-.95 4.57-.03.32c0 .41.17.79.44 1.06L9.83 23l6.59-6.59c.36-.36.58-.86.58-1.41V5c0-1.1-.9-2-2-2zm4 0v12h4V3h-4z" }
        }
    }
}

#[component]
pub fn IconShare(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M18 16.08c-.76 0-1.44.3-1.96.77L8.91 12.7c.05-.23.09-.46.09-.7s-.04-.47-.09-.7l7.05-4.11c.54.5 1.25.81 2.04.81 1.66 0 3-1.34 3-3s-1.34-3-3-3-3 1.34-3 3c0 .24.04.47.09.7L8.04 9.81C7.5 9.31 6.79 9 6 9c-1.66 0-3 1.34-3 3s1.34 3 3 3c.79 0 1.5-.31 2.04-.81l7.12 4.16c-.05.21-.08.43-.08.65 0 1.61 1.31 2.92 2.92 2.92 1.61 0 2.92-1.31 2.92-2.92s-1.31-2.92-2.92-2.92z" }
        }
    }
}

#[component]
pub fn IconBookmark(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M17 3H7c-1.1 0-2 .9-2 2v16l7-3 7 3V5c0-1.1-.9-2-2-2z" }
        }
    }
}

#[component]
pub fn IconDownload(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M5 20h14v-2H5v2zM19 9h-4V3H9v6H5l7 7 7-7z" }
        }
    }
}

#[component]
pub fn IconComment(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M21.99 4c0-1.1-.89-2-1.99-2H4c-1.1 0-2 .9-2 2v12c0 1.1.9 2 2 2h14l4 4-.01-18z" }
        }
    }
}

#[component]
pub fn IconChevronUp(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M7.41 15.41L12 10.83l4.59 4.58L18 14l-6-6-6 6z" }
        }
    }
}

#[component]
pub fn IconChevronDown(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M7.41 8.59L12 13.17l4.59-4.58L18 10l-6 6-6-6z" }
        }
    }
}

#[component]
pub fn IconExternalLink(#[props(default = 16)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M19 19H5V5h7V3H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14c1.1 0 2-.9 2-2v-7h-2v7zM14 3v2h3.59l-9.83 9.83 1.41 1.41L19 6.41V10h2V3h-7z" }
        }
    }
}

#[component]
pub fn IconCopy(#[props(default = 16)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M16 1H4c-1.1 0-2 .9-2 2v14h2V3h12V1zm3 4H8c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h11c1.1 0 2-.9 2-2V7c0-1.1-.9-2-2-2zm0 16H8V7h11v14z" }
        }
    }
}

#[component]
pub fn IconClock(#[props(default = 16)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M12 2a10 10 0 1 0 10 10A10 10 0 0 0 12 2zm1 11h-2V7h2v6zm3 3.2l-1 1.7-4-2.3V11h2v3.3l3 1.9z" }
        }
    }
}

#[component]
pub fn IconFolder(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M10 4H4c-1.1 0-2 .9-2 2v12c0 1.1.9 2 2 2h16c1.1 0 2-.9 2-2V8c0-1.1-.9-2-2-2h-8l-2-2z" }
        }
    }
}

#[component]
pub fn IconTrash(#[props(default = 16)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M6 19c0 1.1.9 2 2 2h8c1.1 0 2-.9 2-2V7H6v12zM19 4h-3.5l-1-1h-5l-1 1H5v2h14V4z" }
        }
    }
}

#[component]
pub fn IconEdit(#[props(default = 16)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M3 17.25V21h3.75L17.81 9.94l-3.75-3.75L3 17.25zM20.71 7.04a1 1 0 0 0 0-1.41l-2.34-2.34a1 1 0 0 0-1.41 0l-1.83 1.83 3.75 3.75 1.83-1.83z" }
        }
    }
}

#[component]
pub fn IconRefresh(#[props(default = 16)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M17.65 6.35A7.958 7.958 0 0 0 12 4c-4.42 0-7.99 3.58-7.99 8s3.57 8 7.99 8c3.73 0 6.84-2.55 7.73-6h-2.08A5.99 5.99 0 0 1 12 18c-3.31 0-6-2.69-6-6s2.69-6 6-6c1.66 0 3.14.69 4.22 1.78L13 11h7V4l-2.35 2.35z" }
        }
    }
}

#[component]
pub fn IconCheck(#[props(default = 16)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M9 16.17L4.83 12l-1.42 1.41L9 19 21 7l-1.41-1.41z" }
        }
    }
}

#[component]
pub fn IconPlus(#[props(default = 16)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M19 13h-6v6h-2v-6H5v-2h6V5h2v6h6v2z" }
        }
    }
}

#[component]
pub fn IconPlayNext(#[props(default = 16)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M4 6h12v2H4V6zm0 4h12v2H4v-2zm0 4h8v2H4v-2zm10 0v6l5-3-5-3z" }
        }
    }
}

#[component]
pub fn IconStats(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M5 9.2h3V19H5V9.2zM10.6 5h2.8v14h-2.8V5zm5.6 8H19v6h-2.8v-6z" }
        }
    }
}

#[component]
pub fn IconAudioOnly(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M12 3a9 9 0 0 0-9 9v7c0 1.1.9 2 2 2h4v-8H5v-1c0-3.87 3.13-7 7-7s7 3.13 7 7v1h-4v8h4c1.1 0 2-.9 2-2v-7a9 9 0 0 0-9-9z" }
        }
    }
}

#[component]
pub fn IconPauseCircle(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm-1 14H9V8h2v8zm4 0h-2V8h2v8z" }
        }
    }
}

#[component]
pub fn IconInfo(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M11 7h2v2h-2V7zm0 4h2v6h-2v-6zm1-9C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm0 18c-4.41 0-8-3.59-8-8s3.59-8 8-8 8 3.59 8 8-3.59 8-8 8z" }
        }
    }
}

#[component]
pub fn IconHeart(#[props(default = 16)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M12 21.35l-1.45-1.32C5.4 15.36 2 12.28 2 8.5 2 5.42 4.42 3 7.5 3c1.74 0 3.41.81 4.5 2.09C13.09 3.81 14.76 3 16.5 3 19.58 3 22 5.42 22 8.5c0 3.78-3.4 6.86-8.55 11.54L12 21.35z" }
        }
    }
}

#[component]
pub fn IconPipWindow(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M21 3H3c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h18c1.1 0 2-.9 2-2V5c0-1.1-.9-2-2-2zm0 16H3V5h18v14zm-10-7h8v6h-8v-6z" }
        }
    }
}

#[component]
pub fn IconTimer(#[props(default = 18)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M15 1H9v2h6V1zm-4 13h2V8h-2v6zm8.03-6.61l1.42-1.42c-.43-.51-.9-.99-1.41-1.41l-1.42 1.42A8.962 8.962 0 0 0 12 4c-4.97 0-9 4.03-9 9s4.03 9 9 9 9-4.03 9-9c0-2.12-.74-4.07-1.97-5.61zM12 20c-3.87 0-7-3.13-7-7s3.13-7 7-7 7 3.13 7 7-3.13 7-7 7z" }
        }
    }
}

#[component]
pub fn IconShield(#[props(default = 16)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M12 1L3 5v6c0 5.55 3.84 10.74 9 12 5.16-1.26 9-6.45 9-12V5l-9-4zm-1 14l-3.5-3.5 1.41-1.41L11 12.17l4.59-4.58L17 9l-6 6z" }
        }
    }
}

#[component]
pub fn IconVideoUpload(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M17 10.5V7c0-.55-.45-1-1-1H4c-.55 0-1 .45-1 1v10c0 .55.45 1 1 1h12c.55 0 1-.45 1-1v-3.5l4 4v-11l-4 4zM14 13h-3v3H9v-3H6v-2h3V8h2v3h3v2z" }
        }
    }
}

#[component]
pub fn IconUpload(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M5 20h14v-2H5v2zm0-10h4v6h6v-6h4l-7-7-7 7z" }
        }
    }
}

#[component]
pub fn IconStudio(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M18 4l2 4h-3l-2-4h-2l2 4h-3l-2-4H8l2 4H7L5 4H4c-1.1 0-1.99.9-1.99 2L2 18c0 1.1.9 2 2 2h16c1.1 0 2-.9 2-2V4h-4z" }
        }
    }
}

#[component]
pub fn IconGlobe(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M12 2C6.48 2 2 6.48 2 12s4.48 10 10 10 10-4.48 10-10S17.52 2 12 2zm-1 17.93c-3.95-.49-7-3.85-7-7.93 0-.62.08-1.21.21-1.79L9 15v1c0 1.1.9 2 2 2v1.93zm6.9-2.54c-.26-.81-1-1.39-1.9-1.39h-1v-3c0-.55-.45-1-1-1H8v-2h2c.55 0 1-.45 1-1V7h2c1.1 0 2-.9 2-2v-.41c2.93 1.19 5 4.06 5 7.41 0 2.08-.8 3.97-2.1 5.39z" }
        }
    }
}

#[component]
pub fn IconLink(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M3.9 12c0-1.71 1.39-3.1 3.1-3.1h4V7H7c-2.76 0-5 2.24-5 5s2.24 5 5 5h4v-1.9H7c-1.71 0-3.1-1.39-3.1-3.1zM8 13h8v-2H8v2zm9-6h-4v1.9h4c1.71 0 3.1 1.39 3.1 3.1s-1.39 3.1-3.1 3.1h-4V17h4c2.76 0 5-2.24 5-5s-2.24-5-5-5z" }
        }
    }
}

#[component]
pub fn IconLock(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M18 8h-1V6c0-2.76-2.24-5-5-5S7 3.24 7 6v2H6c-1.1 0-2 .9-2 2v10c0 1.1.9 2 2 2h12c1.1 0 2-.9 2-2V10c0-1.1-.9-2-2-2zm-6 9c-1.1 0-2-.9-2-2s.9-2 2-2 2 .9 2 2-.9 2-2 2zm3.1-9H8.9V6c0-1.71 1.39-3.1 3.1-3.1 1.71 0 3.1 1.39 3.1 3.1v2z" }
        }
    }
}

#[component]
pub fn IconImage(#[props(default = 20)] size: u32) -> Element {
    let sz = icon_rem(size);
    rsx! {
        svg { width: "{sz}", height: "{sz}", style: "flex-shrink: 0;", view_box: "0 0 24 24", fill: "currentColor",
            path { d: "M21 19V5c0-1.1-.9-2-2-2H5c-1.1 0-2 .9-2 2v14c0 1.1.9 2 2 2h14c1.1 0 2-.9 2-2zM8.5 13.5l2.5 3.01L14.5 12l4.5 6H5l3.5-4.5z" }
        }
    }
}
