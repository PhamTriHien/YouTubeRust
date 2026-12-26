use std::f32::consts::TAU;

use eframe::egui::{
    Color32, CornerRadius, CursorIcon, Painter, Pos2, Rect, Response, Role, Sense, Shape, Stroke,
    StrokeKind, Ui, Vec2, WidgetInfo, epaint::PathShape, pos2, vec2,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Play,
    Pause,
    SkipNext,
    SkipPrev,
    VolumeHigh,
    VolumeLow,
    VolumeMute,
    Captions,
    Fullscreen,
    FullscreenExit,
    Theater,
    MiniPlayer,
    Pip,
    Settings,
    Search,
    Home,
    Shorts,
    Subscriptions,
    History,
    Playlist,
    WatchLater,
    Liked,
    Downloads,
    Studio,
    Bell,
    Queue,
    Shuffle,
    Repeat,
    RepeatOne,
    ThumbUp,
    ThumbDown,
    Check,
    Verified,
    MoreVert,
    Back,
    Forward,
    Close,
    Trash,
    Edit,
    Folder,
    Share,
    Refresh,
    Plus,
    Menu,
    Upload,
    Info,
    Filter,
    Pin,
    Heart,
    Keyboard,
    ExternalLink,
    Copy,
    ChevronDown,
    ChevronUp,
    Shield,
    Warning,
}

struct Canvas {
    origin: Pos2,
    scale: f32,
    stroke_w: f32,
}

impl Canvas {
    fn from_rect(rect: Rect) -> Self {
        let side = rect.width().min(rect.height()).max(1.0);
        let origin = pos2(
            rect.center().x - side * 0.5,
            rect.center().y - side * 0.5,
        );
        Self {
            origin,
            scale: side / 24.0,
            stroke_w: (side * 0.085).clamp(1.25, 2.6),
        }
    }

    fn pt(&self, x: f32, y: f32) -> Pos2 {
        pos2(self.origin.x + x * self.scale, self.origin.y + y * self.scale)
    }

    fn rect(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
        Rect::from_min_max(self.pt(x0, y0), self.pt(x1, y1))
    }

    fn s(&self, v: f32) -> f32 {
        v * self.scale
    }

    fn stroke(&self, color: Color32) -> Stroke {
        Stroke::new(self.stroke_w, color)
    }

    fn thin_stroke(&self, color: Color32) -> Stroke {
        Stroke::new((self.stroke_w * 0.8).max(1.0), color)
    }

    fn arc_points(&self, cx: f32, cy: f32, r: f32, start_deg: f32, end_deg: f32, steps: usize) -> Vec<Pos2> {
        let mut pts = Vec::with_capacity(steps + 1);
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let rad = (start_deg + (end_deg - start_deg) * t).to_radians();
            pts.push(self.pt(cx + r * rad.cos(), cy + r * rad.sin()));
        }
        pts
    }
}

pub fn draw_icon(painter: &Painter, rect: Rect, icon: Icon, color: Color32) {
    let c = Canvas::from_rect(rect);
    let stroke = c.stroke(color);
    let thin = c.thin_stroke(color);

    match icon {
        Icon::Play => {
            painter.add(Shape::convex_polygon(
                vec![c.pt(7.0, 4.5), c.pt(19.5, 12.0), c.pt(7.0, 19.5)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Pause => {
            let r = CornerRadius::same((c.s(1.2).round() as u8).max(1));
            painter.rect_filled(c.rect(6.0, 4.5, 10.2, 19.5), r, color);
            painter.rect_filled(c.rect(13.8, 4.5, 18.0, 19.5), r, color);
        }
        Icon::SkipNext => {
            painter.add(Shape::convex_polygon(
                vec![c.pt(5.0, 5.5), c.pt(14.8, 12.0), c.pt(5.0, 18.5)],
                color,
                Stroke::NONE,
            ));
            painter.rect_filled(
                c.rect(16.2, 5.5, 19.0, 18.5),
                CornerRadius::same(1),
                color,
            );
        }
        Icon::SkipPrev => {
            painter.rect_filled(
                c.rect(5.0, 5.5, 7.8, 18.5),
                CornerRadius::same(1),
                color,
            );
            painter.add(Shape::convex_polygon(
                vec![c.pt(19.0, 5.5), c.pt(19.0, 18.5), c.pt(9.2, 12.0)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::VolumeHigh => {
            draw_speaker(painter, &c, color);
            painter.add(Shape::Path(PathShape::line(
                c.arc_points(12.2, 12.0, 4.2, -45.0, 45.0, 8),
                thin,
            )));
            painter.add(Shape::Path(PathShape::line(
                c.arc_points(12.2, 12.0, 7.4, -50.0, 50.0, 10),
                thin,
            )));
        }
        Icon::VolumeLow => {
            draw_speaker(painter, &c, color);
            painter.add(Shape::Path(PathShape::line(
                c.arc_points(12.2, 12.0, 4.4, -45.0, 45.0, 8),
                thin,
            )));
        }
        Icon::VolumeMute => {
            draw_speaker(painter, &c, color);
            painter.line_segment([c.pt(15.5, 9.0), c.pt(21.0, 15.0)], stroke);
            painter.line_segment([c.pt(21.0, 9.0), c.pt(15.5, 15.0)], stroke);
        }
        Icon::Captions => {
            let r = CornerRadius::same((c.s(2.0).round() as u8).max(1));
            painter.rect_stroke(c.rect(3.0, 5.0, 21.0, 19.0), r, stroke, StrokeKind::Middle);
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(10.5, 9.5), c.pt(7.2, 9.5), c.pt(7.2, 14.5), c.pt(10.5, 14.5)],
                thin,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(16.8, 9.5), c.pt(13.5, 9.5), c.pt(13.5, 14.5), c.pt(16.8, 14.5)],
                thin,
            )));
        }
        Icon::Fullscreen => {
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(4.5, 9.5), c.pt(4.5, 4.5), c.pt(9.5, 4.5)],
                stroke,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(14.5, 4.5), c.pt(19.5, 4.5), c.pt(19.5, 9.5)],
                stroke,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(19.5, 14.5), c.pt(19.5, 19.5), c.pt(14.5, 19.5)],
                stroke,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(9.5, 19.5), c.pt(4.5, 19.5), c.pt(4.5, 14.5)],
                stroke,
            )));
        }
        Icon::FullscreenExit => {
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(4.5, 9.5), c.pt(9.5, 9.5), c.pt(9.5, 4.5)],
                stroke,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(14.5, 4.5), c.pt(14.5, 9.5), c.pt(19.5, 9.5)],
                stroke,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(19.5, 14.5), c.pt(14.5, 14.5), c.pt(14.5, 19.5)],
                stroke,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(9.5, 19.5), c.pt(9.5, 14.5), c.pt(4.5, 14.5)],
                stroke,
            )));
        }
        Icon::Theater => {
            let r = CornerRadius::same((c.s(2.0).round() as u8).max(1));
            painter.rect_stroke(c.rect(2.5, 6.0, 21.5, 18.0), r, stroke, StrokeKind::Middle);
            painter.rect_filled(c.rect(5.5, 9.0, 18.5, 15.0), CornerRadius::same(1), color.gamma_multiply(0.35));
        }
        Icon::MiniPlayer => {
            let r = CornerRadius::same((c.s(2.0).round() as u8).max(1));
            painter.rect_stroke(c.rect(3.0, 4.5, 21.0, 19.5), r, stroke, StrokeKind::Middle);
            painter.rect_filled(c.rect(12.0, 12.5, 19.0, 17.5), CornerRadius::same(1), color);
        }
        Icon::Pip => {
            let r = CornerRadius::same((c.s(2.0).round() as u8).max(1));
            painter.rect_stroke(c.rect(2.5, 4.5, 21.5, 19.5), r, stroke, StrokeKind::Middle);
            painter.rect_filled(c.rect(11.5, 11.5, 19.5, 17.5), CornerRadius::same(1), color);
            painter.line_segment([c.pt(6.0, 8.0), c.pt(10.5, 11.5)], thin);
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(7.2, 11.5), c.pt(10.5, 11.5), c.pt(10.5, 8.2)],
                thin,
            )));
        }
        Icon::Settings => {
            painter.circle_stroke(c.pt(12.0, 12.0), c.s(3.2), stroke);
            painter.circle_stroke(c.pt(12.0, 12.0), c.s(6.6), thin);
            for i in 0..8 {
                let ang = (i as f32) * (TAU / 8.0);
                let p0 = c.pt(12.0 + 6.6 * ang.cos(), 12.0 + 6.6 * ang.sin());
                let p1 = c.pt(12.0 + 9.2 * ang.cos(), 12.0 + 9.2 * ang.sin());
                painter.line_segment([p0, p1], stroke);
            }
        }
        Icon::Search => {
            painter.circle_stroke(c.pt(10.5, 10.5), c.s(6.0), stroke);
            painter.line_segment([c.pt(15.0, 15.0), c.pt(20.0, 20.0)], stroke);
        }
        Icon::Home => {
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(3.5, 11.5), c.pt(12.0, 4.0), c.pt(20.5, 11.5)],
                stroke,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![
                    c.pt(5.5, 10.5),
                    c.pt(5.5, 19.5),
                    c.pt(10.0, 19.5),
                    c.pt(10.0, 14.0),
                    c.pt(14.0, 14.0),
                    c.pt(14.0, 19.5),
                    c.pt(18.5, 19.5),
                    c.pt(18.5, 10.5),
                ],
                stroke,
            )));
        }
        Icon::Shorts => {
            painter.add(Shape::Path(PathShape::closed_line(
                vec![
                    c.pt(15.5, 3.0),
                    c.pt(19.0, 6.8),
                    c.pt(16.0, 10.5),
                    c.pt(19.0, 13.8),
                    c.pt(8.5, 21.0),
                    c.pt(5.0, 17.2),
                    c.pt(8.0, 13.5),
                    c.pt(5.0, 10.2),
                ],
                stroke,
            )));
            painter.add(Shape::convex_polygon(
                vec![c.pt(10.0, 9.2), c.pt(15.2, 12.0), c.pt(10.0, 14.8)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Subscriptions => {
            painter.line_segment([c.pt(6.5, 4.0), c.pt(17.5, 4.0)], stroke);
            painter.line_segment([c.pt(4.5, 7.2), c.pt(19.5, 7.2)], stroke);
            let r = CornerRadius::same((c.s(2.0).round() as u8).max(1));
            painter.rect_stroke(c.rect(3.0, 10.2, 21.0, 20.5), r, stroke, StrokeKind::Middle);
            painter.add(Shape::convex_polygon(
                vec![c.pt(10.0, 12.8), c.pt(15.4, 15.4), c.pt(10.0, 18.0)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::History => {
            painter.add(Shape::Path(PathShape::line(
                c.arc_points(12.5, 12.0, 7.5, -145.0, 145.0, 18),
                stroke,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(3.5, 7.0), c.pt(5.8, 9.2), c.pt(8.8, 7.2)],
                stroke,
            )));
            painter.line_segment([c.pt(12.5, 12.0), c.pt(12.5, 7.5)], stroke);
            painter.line_segment([c.pt(12.5, 12.0), c.pt(16.0, 14.2)], stroke);
        }
        Icon::Playlist => {
            painter.line_segment([c.pt(3.5, 6.5), c.pt(15.5, 6.5)], stroke);
            painter.line_segment([c.pt(3.5, 11.5), c.pt(15.5, 11.5)], stroke);
            painter.line_segment([c.pt(3.5, 16.5), c.pt(11.5, 16.5)], stroke);
            painter.add(Shape::convex_polygon(
                vec![c.pt(14.5, 13.5), c.pt(20.5, 16.8), c.pt(14.5, 20.0)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::WatchLater => {
            painter.circle_stroke(c.pt(12.0, 12.0), c.s(8.2), stroke);
            painter.line_segment([c.pt(12.0, 12.0), c.pt(12.0, 7.2)], stroke);
            painter.line_segment([c.pt(12.0, 12.0), c.pt(16.2, 14.4)], stroke);
        }
        Icon::Liked | Icon::ThumbUp => {
            painter.rect_stroke(
                c.rect(3.5, 10.5, 7.2, 19.5),
                CornerRadius::same(1),
                stroke,
                StrokeKind::Middle,
            );
            painter.add(Shape::Path(PathShape::closed_line(
                vec![
                    c.pt(7.2, 10.5),
                    c.pt(11.4, 4.5),
                    c.pt(13.2, 5.2),
                    c.pt(12.5, 10.0),
                    c.pt(19.5, 10.0),
                    c.pt(18.0, 19.5),
                    c.pt(7.2, 19.5),
                ],
                stroke,
            )));
        }
        Icon::ThumbDown => {
            painter.rect_stroke(
                c.rect(16.8, 4.5, 20.5, 13.5),
                CornerRadius::same(1),
                stroke,
                StrokeKind::Middle,
            );
            painter.add(Shape::Path(PathShape::closed_line(
                vec![
                    c.pt(16.8, 13.5),
                    c.pt(12.6, 19.5),
                    c.pt(10.8, 18.8),
                    c.pt(11.5, 14.0),
                    c.pt(4.5, 14.0),
                    c.pt(6.0, 4.5),
                    c.pt(16.8, 4.5),
                ],
                stroke,
            )));
        }
        Icon::Downloads => {
            painter.line_segment([c.pt(12.0, 4.0), c.pt(12.0, 15.2)], stroke);
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(7.2, 10.8), c.pt(12.0, 15.6), c.pt(16.8, 10.8)],
                stroke,
            )));
            painter.line_segment([c.pt(4.5, 19.5), c.pt(19.5, 19.5)], stroke);
        }
        Icon::Studio => {
            let pts: Vec<Pos2> = (0..6)
                .map(|i| {
                    let ang = (i as f32) * (TAU / 6.0) - TAU / 12.0;
                    c.pt(12.0 + 8.5 * ang.cos(), 12.0 + 8.5 * ang.sin())
                })
                .collect();
            painter.add(Shape::Path(PathShape::closed_line(pts, stroke)));
            painter.add(Shape::convex_polygon(
                vec![c.pt(9.8, 8.5), c.pt(15.8, 12.0), c.pt(9.8, 15.5)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Bell => {
            let mut pts = Vec::new();
            pts.push(c.pt(5.0, 17.0));
            pts.push(c.pt(6.6, 14.8));
            pts.extend(c.arc_points(12.0, 10.0, 5.4, 180.0, 360.0, 12));
            pts.push(c.pt(17.4, 14.8));
            pts.push(c.pt(19.0, 17.0));
            painter.add(Shape::Path(PathShape::closed_line(pts, stroke)));
            painter.add(Shape::Path(PathShape::line(
                c.arc_points(12.0, 17.4, 2.2, 0.0, 180.0, 6),
                stroke,
            )));
        }
        Icon::Queue => {
            painter.line_segment([c.pt(4.0, 6.0), c.pt(20.0, 6.0)], stroke);
            painter.line_segment([c.pt(4.0, 11.0), c.pt(14.5, 11.0)], stroke);
            painter.line_segment([c.pt(4.0, 16.0), c.pt(12.5, 16.0)], stroke);
            painter.add(Shape::convex_polygon(
                vec![c.pt(15.0, 12.5), c.pt(20.5, 15.8), c.pt(15.0, 19.0)],
                color,
                Stroke::NONE,
            ));
        }
        Icon::Shuffle => {
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(4.0, 7.5), c.pt(8.5, 7.5), c.pt(15.0, 16.5), c.pt(19.5, 16.5)],
                stroke,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(4.0, 16.5), c.pt(8.5, 16.5), c.pt(15.0, 7.5), c.pt(19.5, 7.5)],
                stroke,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(17.2, 5.2), c.pt(19.8, 7.5), c.pt(17.2, 9.8)],
                thin,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(17.2, 14.2), c.pt(19.8, 16.5), c.pt(17.2, 18.8)],
                thin,
            )));
        }
        Icon::Repeat => {
            draw_repeat_arrows(painter, &c, stroke, thin);
        }
        Icon::RepeatOne => {
            draw_repeat_arrows(painter, &c, stroke, thin);
            painter.line_segment([c.pt(12.0, 9.2), c.pt(12.0, 14.8)], stroke);
            painter.line_segment([c.pt(10.6, 10.4), c.pt(12.0, 9.2)], thin);
        }
        Icon::Check => {
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(4.8, 12.4), c.pt(9.8, 17.4), c.pt(19.4, 6.8)],
                stroke,
            )));
        }
        Icon::Verified => {
            painter.circle_filled(c.pt(12.0, 12.0), c.s(8.5), color);
            let check_color = if u16::from(color.r()) + u16::from(color.g()) + u16::from(color.b()) > 380 {
                Color32::from_rgb(0x10, 0x10, 0x14)
            } else {
                Color32::WHITE
            };
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(7.8, 12.2), c.pt(10.8, 15.2), c.pt(16.5, 9.0)],
                Stroke::new((c.stroke_w * 1.05).max(1.4), check_color),
            )));
        }
        Icon::MoreVert => {
            let r = c.s(1.6).max(1.2);
            painter.circle_filled(c.pt(12.0, 6.0), r, color);
            painter.circle_filled(c.pt(12.0, 12.0), r, color);
            painter.circle_filled(c.pt(12.0, 18.0), r, color);
        }
        Icon::Back => {
            painter.line_segment([c.pt(19.0, 12.0), c.pt(5.5, 12.0)], stroke);
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(11.2, 6.0), c.pt(5.2, 12.0), c.pt(11.2, 18.0)],
                stroke,
            )));
        }
        Icon::Forward => {
            painter.line_segment([c.pt(5.0, 12.0), c.pt(18.5, 12.0)], stroke);
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(12.8, 6.0), c.pt(18.8, 12.0), c.pt(12.8, 18.0)],
                stroke,
            )));
        }
        Icon::Close => {
            painter.line_segment([c.pt(6.0, 6.0), c.pt(18.0, 18.0)], stroke);
            painter.line_segment([c.pt(18.0, 6.0), c.pt(6.0, 18.0)], stroke);
        }
        Icon::Trash => {
            painter.line_segment([c.pt(4.5, 7.0), c.pt(19.5, 7.0)], stroke);
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(9.0, 7.0), c.pt(9.8, 4.5), c.pt(14.2, 4.5), c.pt(15.0, 7.0)],
                stroke,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(6.5, 7.0), c.pt(7.5, 19.5), c.pt(16.5, 19.5), c.pt(17.5, 7.0)],
                stroke,
            )));
            painter.line_segment([c.pt(10.2, 10.5), c.pt(10.5, 16.5)], thin);
            painter.line_segment([c.pt(13.8, 10.5), c.pt(13.5, 16.5)], thin);
        }
        Icon::Edit => {
            painter.add(Shape::Path(PathShape::closed_line(
                vec![
                    c.pt(15.2, 4.5),
                    c.pt(19.5, 8.8),
                    c.pt(9.2, 19.1),
                    c.pt(4.8, 19.4),
                    c.pt(5.1, 15.0),
                ],
                stroke,
            )));
            painter.line_segment([c.pt(13.0, 6.7), c.pt(17.3, 11.0)], thin);
        }
        Icon::Folder => {
            painter.add(Shape::Path(PathShape::closed_line(
                vec![
                    c.pt(3.5, 6.0),
                    c.pt(9.8, 6.0),
                    c.pt(11.8, 8.4),
                    c.pt(20.5, 8.4),
                    c.pt(20.5, 19.0),
                    c.pt(3.5, 19.0),
                ],
                stroke,
            )));
        }
        Icon::Share => {
            let r = c.s(2.1).max(1.4);
            let p_l = c.pt(6.2, 12.0);
            let p_tr = c.pt(17.8, 6.2);
            let p_br = c.pt(17.8, 17.8);
            painter.line_segment([p_l, p_tr], stroke);
            painter.line_segment([p_l, p_br], stroke);
            painter.circle_filled(p_l, r, color);
            painter.circle_filled(p_tr, r, color);
            painter.circle_filled(p_br, r, color);
        }
        Icon::Refresh => {
            painter.add(Shape::Path(PathShape::line(
                c.arc_points(12.0, 12.0, 7.2, -35.0, 265.0, 18),
                stroke,
            )));
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(15.2, 4.5), c.pt(18.4, 7.8), c.pt(14.5, 9.2)],
                stroke,
            )));
        }
        Icon::Plus => {
            painter.line_segment([c.pt(12.0, 5.0), c.pt(12.0, 19.0)], stroke);
            painter.line_segment([c.pt(5.0, 12.0), c.pt(19.0, 12.0)], stroke);
        }
        Icon::Menu => {
            painter.line_segment([c.pt(4.0, 6.8), c.pt(20.0, 6.8)], stroke);
            painter.line_segment([c.pt(4.0, 12.0), c.pt(20.0, 12.0)], stroke);
            painter.line_segment([c.pt(4.0, 17.2), c.pt(20.0, 17.2)], stroke);
        }
        Icon::Upload => {
            painter.line_segment([c.pt(12.0, 15.8), c.pt(12.0, 4.8)], stroke);
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(7.2, 9.4), c.pt(12.0, 4.6), c.pt(16.8, 9.4)],
                stroke,
            )));
            painter.line_segment([c.pt(4.5, 19.5), c.pt(19.5, 19.5)], stroke);
        }
        Icon::Info => {
            painter.circle_stroke(c.pt(12.0, 12.0), c.s(8.4), stroke);
            painter.circle_filled(c.pt(12.0, 8.0), c.s(1.2).max(1.1), color);
            painter.line_segment([c.pt(12.0, 11.0), c.pt(12.0, 16.8)], stroke);
        }
        Icon::Filter => {
            painter.add(Shape::Path(PathShape::closed_line(
                vec![
                    c.pt(3.5, 5.5),
                    c.pt(20.5, 5.5),
                    c.pt(14.0, 12.6),
                    c.pt(14.0, 18.8),
                    c.pt(10.0, 17.0),
                    c.pt(10.0, 12.6),
                ],
                stroke,
            )));
        }
        Icon::Pin => {
            painter.add(Shape::Path(PathShape::closed_line(
                vec![
                    c.pt(8.0, 4.5),
                    c.pt(16.0, 4.5),
                    c.pt(15.0, 10.5),
                    c.pt(18.0, 13.5),
                    c.pt(6.0, 13.5),
                    c.pt(9.0, 10.5),
                ],
                stroke,
            )));
            painter.line_segment([c.pt(12.0, 13.5), c.pt(12.0, 20.5)], stroke);
        }
        Icon::Heart => {
            let mut pts = Vec::new();
            pts.push(c.pt(12.0, 19.4));
            pts.push(c.pt(4.6, 12.2));
            pts.extend(c.arc_points(8.2, 8.6, 3.8, 160.0, 355.0, 8));
            pts.extend(c.arc_points(15.8, 8.6, 3.8, 185.0, 380.0, 8));
            pts.push(c.pt(19.4, 12.2));
            painter.add(Shape::Path(PathShape::closed_line(pts, stroke)));
        }
        Icon::Keyboard => {
            let r = CornerRadius::same((c.s(2.0).round() as u8).max(1));
            painter.rect_stroke(c.rect(2.5, 6.0, 21.5, 18.0), r, stroke, StrokeKind::Middle);
            for gx in [6.0, 9.5, 13.0, 16.5] {
                painter.circle_filled(c.pt(gx, 9.5), c.s(0.9).max(0.9), color);
                painter.circle_filled(c.pt(gx, 12.5), c.s(0.9).max(0.9), color);
            }
            painter.line_segment([c.pt(7.2, 15.5), c.pt(16.8, 15.5)], stroke);
        }
        Icon::ExternalLink => {
            painter.add(Shape::Path(PathShape::line(
                vec![
                    c.pt(11.0, 5.5),
                    c.pt(5.0, 5.5),
                    c.pt(5.0, 19.0),
                    c.pt(18.5, 19.0),
                    c.pt(18.5, 13.0),
                ],
                stroke,
            )));
            painter.line_segment([c.pt(11.5, 12.5), c.pt(19.2, 4.8)], stroke);
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(14.0, 4.8), c.pt(19.2, 4.8), c.pt(19.2, 10.0)],
                stroke,
            )));
        }
        Icon::Copy => {
            let r = CornerRadius::same((c.s(1.6).round() as u8).max(1));
            painter.rect_stroke(c.rect(8.5, 8.0, 19.5, 20.0), r, stroke, StrokeKind::Middle);
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(15.5, 8.0), c.pt(15.5, 4.5), c.pt(4.5, 4.5), c.pt(4.5, 16.0), c.pt(8.5, 16.0)],
                stroke,
            )));
        }
        Icon::ChevronDown => {
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(6.0, 9.0), c.pt(12.0, 15.2), c.pt(18.0, 9.0)],
                stroke,
            )));
        }
        Icon::ChevronUp => {
            painter.add(Shape::Path(PathShape::line(
                vec![c.pt(6.0, 15.0), c.pt(12.0, 8.8), c.pt(18.0, 15.0)],
                stroke,
            )));
        }
        Icon::Shield => {
            painter.add(Shape::Path(PathShape::closed_line(
                vec![
                    c.pt(12.0, 3.5),
                    c.pt(19.0, 6.4),
                    c.pt(18.4, 13.2),
                    c.pt(12.0, 20.5),
                    c.pt(5.6, 13.2),
                    c.pt(5.0, 6.4),
                ],
                stroke,
            )));
        }
        Icon::Warning => {
            painter.add(Shape::Path(PathShape::closed_line(
                vec![c.pt(12.0, 3.8), c.pt(20.6, 19.2), c.pt(3.4, 19.2)],
                stroke,
            )));
            painter.line_segment([c.pt(12.0, 9.2), c.pt(12.0, 14.0)], stroke);
            painter.circle_filled(c.pt(12.0, 16.6), c.s(1.1).max(1.0), color);
        }
    }
}

fn draw_speaker(painter: &Painter, c: &Canvas, color: Color32) {
    painter.add(Shape::convex_polygon(
        vec![
            c.pt(3.5, 9.5),
            c.pt(7.2, 9.5),
            c.pt(7.2, 14.5),
            c.pt(3.5, 14.5),
        ],
        color,
        Stroke::NONE,
    ));
    painter.add(Shape::convex_polygon(
        vec![
            c.pt(7.2, 9.5),
            c.pt(12.2, 5.5),
            c.pt(12.2, 18.5),
            c.pt(7.2, 14.5),
        ],
        color,
        Stroke::NONE,
    ));
}

fn draw_repeat_arrows(painter: &Painter, c: &Canvas, stroke: Stroke, thin: Stroke) {
    painter.add(Shape::Path(PathShape::line(
        vec![c.pt(5.0, 11.0), c.pt(5.0, 7.2), c.pt(18.5, 7.2)],
        stroke,
    )));
    painter.add(Shape::Path(PathShape::line(
        vec![c.pt(15.8, 4.6), c.pt(18.8, 7.2), c.pt(15.8, 9.8)],
        thin,
    )));
    painter.add(Shape::Path(PathShape::line(
        vec![c.pt(19.0, 13.0), c.pt(19.0, 16.8), c.pt(5.5, 16.8)],
        stroke,
    )));
    painter.add(Shape::Path(PathShape::line(
        vec![c.pt(8.2, 14.2), c.pt(5.2, 16.8), c.pt(8.2, 19.4)],
        thin,
    )));
}

pub fn icon_button(
    ui: &mut Ui,
    icon: Icon,
    size: f32,
    color: Color32,
    tooltip: &str,
) -> Response {
    let button_side = (size + 10.0).max(26.0);
    let (rect, mut response) = ui.allocate_exact_size(Vec2::splat(button_side), Sense::click());
    response.widget_info(|| WidgetInfo::labeled(Role::Button, ui.is_enabled(), tooltip));

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if response.is_pointer_button_down_on() {
            painter.circle_filled(rect.center(), rect.width() * 0.5, color.gamma_multiply(0.20));
        } else if response.hovered() || response.has_focus() {
            painter.circle_filled(rect.center(), rect.width() * 0.5, color.gamma_multiply(0.12));
        }
        let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(size));
        draw_icon(painter, icon_rect, icon, color);
    }

    response = response.on_hover_cursor(CursorIcon::PointingHand);
    if !tooltip.is_empty() {
        response = response.on_hover_text(tooltip);
    }
    response
}

pub fn icon_toggle_button(
    ui: &mut Ui,
    icon: Icon,
    size: f32,
    active: bool,
    active_color: Color32,
    inactive_color: Color32,
    tooltip: &str,
) -> Response {
    let button_side = (size + 10.0).max(26.0);
    let (rect, mut response) = ui.allocate_exact_size(Vec2::splat(button_side), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, ui.is_enabled(), active, tooltip));

    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let tint = if active { active_color } else { inactive_color };
        let fill_alpha = if response.is_pointer_button_down_on() {
            0.24
        } else if active && response.hovered() {
            0.22
        } else if active {
            0.15
        } else if response.hovered() || response.has_focus() {
            0.12
        } else {
            0.0
        };
        if fill_alpha > 0.0 {
            painter.circle_filled(
                rect.center(),
                rect.width() * 0.5,
                tint.gamma_multiply(fill_alpha),
            );
        }
        let icon_rect = Rect::from_center_size(rect.center(), Vec2::splat(size));
        draw_icon(painter, icon_rect, icon, tint);
    }

    response = response.on_hover_cursor(CursorIcon::PointingHand);
    if !tooltip.is_empty() {
        response = response.on_hover_text(tooltip);
    }
    response
}

pub fn draw_brand_logo(painter: &Painter, rect: Rect) {
    let aspect = 1.42_f32;
    let (pill_w, pill_h) = if rect.width() / rect.height().max(1.0) > aspect {
        (rect.height() * aspect, rect.height())
    } else {
        (rect.width(), rect.width() / aspect)
    };
    let pill = Rect::from_center_size(rect.center(), vec2(pill_w, pill_h));
    let radius = (pill_h * 0.27).round().clamp(2.0, 255.0) as u8;
    painter.rect_filled(
        pill,
        CornerRadius::same(radius),
        Color32::from_rgb(0xE6, 0x18, 0x23),
    );

    let cx = pill.center().x;
    let cy = pill.center().y;
    let tri_l = cx - pill_w * 0.13;
    let tri_r = cx + pill_w * 0.19;
    let tri_half_h = pill_h * 0.24;
    painter.add(Shape::convex_polygon(
        vec![
            pos2(tri_l, cy - tri_half_h),
            pos2(tri_r, cy),
            pos2(tri_l, cy + tri_half_h),
        ],
        Color32::WHITE,
        Stroke::NONE,
    ));
}

pub fn build_app_icon_rgba(size: u32) -> Vec<u8> {
    if size == 0 {
        return Vec::new();
    }
    let dim = size as usize;
    let s = size as f32;
    let mut rgba = vec![0u8; dim * dim * 4];

    let margin_x = s * 0.0625;
    let margin_y = s * 0.1875;
    let radius = s * 0.15625;
    let left = margin_x;
    let right = s - margin_x;
    let top = margin_y;
    let bottom = s - margin_y;
    let inner_l = left + radius;
    let inner_r = right - radius;
    let inner_t = top + radius;
    let inner_b = bottom - radius;
    let cx = s * 0.5;
    let cy = s * 0.5;
    let tri_l = cx - s * 0.10;
    let tri_r = cx + s * 0.16;

    const SAMPLES: usize = 4;
    const INV_SAMPLES: f32 = 1.0 / (SAMPLES * SAMPLES) as f32;

    for y in 0..dim {
        for x in 0..dim {
            let mut r_acc = 0.0_f32;
            let mut g_acc = 0.0_f32;
            let mut b_acc = 0.0_f32;
            let mut a_acc = 0.0_f32;

            for sy in 0..SAMPLES {
                let fy = y as f32 + (sy as f32 + 0.5) / SAMPLES as f32;
                for sx in 0..SAMPLES {
                    let fx = x as f32 + (sx as f32 + 0.5) / SAMPLES as f32;
                    if fx < left || fx > right || fy < top || fy > bottom {
                        continue;
                    }
                    let dx = if fx < inner_l {
                        inner_l - fx
                    } else if fx > inner_r {
                        fx - inner_r
                    } else {
                        0.0
                    };
                    let dy = if fy < inner_t {
                        inner_t - fy
                    } else if fy > inner_b {
                        fy - inner_b
                    } else {
                        0.0
                    };
                    if dx * dx + dy * dy > radius * radius {
                        continue;
                    }

                    let in_tri = fx >= tri_l
                        && fx <= tri_r
                        && (fy - cy).abs() <= (tri_r - fx) * 0.57;
                    if in_tri {
                        r_acc += 255.0;
                        g_acc += 255.0;
                        b_acc += 255.0;
                    } else {
                        r_acc += 230.0;
                        g_acc += 24.0;
                        b_acc += 35.0;
                    }
                    a_acc += 1.0;
                }
            }

            if a_acc > 0.0 {
                let idx = (y * dim + x) * 4;
                rgba[idx] = (r_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 1] = (g_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 2] = (b_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                rgba[idx + 3] = (a_acc * INV_SAMPLES * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    rgba
}
