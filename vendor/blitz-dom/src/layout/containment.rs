//! sarko patch: size containment, `content-visibility` and `contain-intrinsic-size`.
//! `content-visibility: auto` is treated as `visible`: nothing is skipped while off screen.

use style::computed_values::content_visibility::T as ContentVisibility;
use style::values::computed::{Contain, ContainIntrinsicSize, ContainerType, Display, Size};
use style::values::specified::box_::{DisplayInside, DisplayOutside};

use crate::Node;

/// Whether `display` is a box that size containment applies to
pub(crate) fn takes_containment(display: Display) -> bool {
    !(display.outside() == DisplayOutside::Inline && display.inside() == DisplayInside::Flow)
        && display.outside() != DisplayOutside::InternalTable
        && display.inside() != DisplayInside::Table
}

/// `content-visibility: hidden`: the box generates no boxes for its contents
pub(crate) fn skips_contents(node: &Node) -> bool {
    node.primary_styles().is_some_and(|style| {
        style.get_box().content_visibility == ContentVisibility::Hidden
            && takes_containment(style.get_box().display)
    })
}

/// A box with size or inline-size containment, in the axes of its own writing mode
#[derive(Clone, Copy)]
pub(crate) struct Contained {
    /// The content size it is laid out with
    pub size: taffy::Size<f32>,
    /// Its contents are skipped (`content-visibility: hidden`)
    pub skipped: bool,
    /// Only the inline size ignores the contents: the height is theirs
    pub inline_only: bool,
}

pub(crate) fn size_containment(node: &Node) -> Option<Contained> {
    node.element_data()?;
    let style = node.primary_styles()?;
    let skipped = style.get_box().content_visibility == ContentVisibility::Hidden;
    // A query container has the containment of the axes it can be queried on
    let (contain, container) = (style.get_box().contain, style.get_box().container_type);
    let both = skipped || contain.contains(Contain::SIZE) || container.contains(ContainerType::SIZE);
    let inline = contain.contains(Contain::INLINE_SIZE) || container.contains(ContainerType::INLINE_SIZE);
    if !(both || inline) || !takes_containment(style.get_box().display) {
        return None;
    }
    // A canvas with one side set keeps the aspect ratio of its bitmap, as in browsers
    let position = style.get_position();
    if node.element_data()?.name.local == *"canvas" && (matches!(position.width, Size::LengthPercentage(_))
        || matches!(position.height, Size::LengthPercentage(_))) {
        return None;
    }
    // ponytail: `auto <length>` does not remember the last rendered size
    let length = |size: &ContainIntrinsicSize| match size {
        ContainIntrinsicSize::Length(length) | ContainIntrinsicSize::AutoLength(length) => {
            length.0.px()
        }
        _ => 0.0,
    };
    let intrinsic = taffy::Size {
        width: length(&position.contain_intrinsic_width),
        height: length(&position.contain_intrinsic_height),
    };
    // The box is laid out in the axes of its own writing mode
    #[cfg(feature = "writing-mode")]
    let intrinsic = match node.writing_mode().is_vertical() {
        true => intrinsic.transpose(),
        false => intrinsic,
    };
    Some(Contained { size: intrinsic, skipped, inline_only: !both })
}
