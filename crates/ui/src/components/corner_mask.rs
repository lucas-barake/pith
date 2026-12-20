use gpui::{AnyElement, Hsla, Rems};

use crate::prelude::*;

/// The radius [`CornerMask`] cuts, equal to `rounded_lg`.
const RADIUS: Rems = rems(0.5);

/// Rounds the corners of a rectangular surface whose children paint their own
/// backgrounds edge to edge.
///
/// GPUI clips children to rectangles, so `rounded_*` on a container does not
/// round an editor or panel painted inside it. Add this as the container's last
/// child: it paints the area outside each `rounded_lg` corner in `color`,
/// which should match what is behind the surface.
#[derive(IntoElement)]
pub struct CornerMask {
    color: Hsla,
}

impl CornerMask {
    pub fn new(color: Hsla) -> Self {
        Self { color }
    }
}

#[derive(Clone, Copy)]
enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl RenderOnce for CornerMask {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        let radius = RADIUS.to_pixels(window.rem_size()).round();
        div()
            .absolute()
            .inset_0()
            .children(
                [
                    Corner::TopLeft,
                    Corner::TopRight,
                    Corner::BottomLeft,
                    Corner::BottomRight,
                ]
                .map(|corner| corner_piece(corner, radius, self.color)),
            )
    }
}

/// One `radius`-sized square in the corner, clipped to a ring whose inner
/// edge is the rounded corner's arc. The ring is twice the radius wide so it
/// covers the square's far corner, at distance `radius * sqrt(2)`.
fn corner_piece(corner: Corner, radius: Pixels, color: Hsla) -> AnyElement {
    let (left, top) = match corner {
        Corner::TopLeft => (true, true),
        Corner::TopRight => (false, true),
        Corner::BottomLeft => (true, false),
        Corner::BottomRight => (false, false),
    };
    let arc_center_x = if left { radius } else { px(0.) };
    let arc_center_y = if top { radius } else { px(0.) };

    div()
        .absolute()
        .size(radius)
        .overflow_hidden()
        .map(|this| if left { this.left_0() } else { this.right_0() })
        .map(|this| if top { this.top_0() } else { this.bottom_0() })
        .child(
            div()
                .absolute()
                .left(arc_center_x - radius * 2.)
                .top(arc_center_y - radius * 2.)
                .size(radius * 4.)
                .rounded(radius * 2.)
                .border(radius)
                .border_color(color),
        )
        .into_any_element()
}
