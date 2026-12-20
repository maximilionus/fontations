//! Entry point to hinting algorithm.

mod edges;
mod outline;

use super::{
    metrics::{scale_style_metrics, Scale, UnscaledStyleMetrics},
    outline::Outline,
    recorder::HintsRecorder,
    style::{GlyphStyle, ScriptGroup},
    topo::{self, Axis, Dimension},
    QuirksMode, ScaleFlags,
};
use crate::outline::cff::darkening_amount;

/// Captures adjusted horizontal scale and outer edge positions to be used
/// for horizontal metrics adjustments.
#[derive(Copy, Clone, PartialEq, Default, Debug)]
pub(crate) struct EdgeMetrics {
    pub left_opos: i32,
    pub left_pos: i32,
    pub right_opos: i32,
    pub right_pos: i32,
}

#[derive(Copy, Clone, PartialEq, Default, Debug)]
pub(crate) struct HintedMetrics {
    pub x_scale: i32,
    /// This will be `None` when we've identified fewer than two horizontal
    /// edges in the outline. This will occur for empty outlines and outlines
    /// that are degenerate (all x coordinates have the same value, within
    /// a threshold). In these cases, horizontal metrics will not be adjusted.
    pub edge_metrics: Option<EdgeMetrics>,
}

/// Applies the complete hinting process to a latin outline.
///
/// See <https://gitlab.freedesktop.org/freetype/freetype/-/blob/57617782464411201ce7bbc93b086c1b4d7d84a5/src/autofit/aflatin.c#L3554>
pub(crate) fn hint_outline(
    outline: &mut Outline,
    metrics: &UnscaledStyleMetrics,
    scale: &Scale,
    glyph_style: Option<GlyphStyle>,
    darkening_parameters: Option<[u16; 8]>,
) -> HintedMetrics {
    hint_outline_impl(
        outline,
        metrics,
        scale,
        glyph_style,
        darkening_parameters,
        None,
    )
    .hinted_metrics
}

pub(crate) struct HintedPlan {
    pub hinted_metrics: HintedMetrics,
    pub axes: [Option<Axis>; 2],
}

/// Increases the distance between linked stem edges by FreeType's
/// width-dependent darkening amount. Edge positions are in 26.6 pixels;
/// curve coordinates are thousandths of a pixel.
fn darken_linked_edges(axis: &mut Axis, parameters: [u16; 8]) {
    let edges = axis.edges.as_mut_slice();
    for edge_ix in 0..edges.len() {
        let Some(link_ix) = edges[edge_ix].link_ix.map(usize::from) else {
            continue;
        };
        if edge_ix >= link_ix || link_ix >= edges.len() {
            continue;
        }
        let width = edges[link_ix].opos.abs_diff(edges[edge_ix].opos);
        if width == 0 {
            continue;
        }
        let width_milli = (i64::from(width) * 1000 / 64).clamp(0, i64::from(u16::MAX)) as u16;
        let amount = darkening_amount(width_milli, parameters);
        let half_amount = i32::from(amount) * 64 / 2000;
        if edges[edge_ix].opos < edges[link_ix].opos {
            edges[edge_ix].pos = edges[edge_ix].pos.saturating_sub(half_amount);
            edges[link_ix].pos = edges[link_ix].pos.saturating_add(half_amount);
        } else {
            edges[edge_ix].pos = edges[edge_ix].pos.saturating_add(half_amount);
            edges[link_ix].pos = edges[link_ix].pos.saturating_sub(half_amount);
        }
    }
}

pub(crate) fn hint_outline_with_recorder(
    outline: &mut Outline,
    metrics: &UnscaledStyleMetrics,
    scale: &Scale,
    glyph_style: Option<GlyphStyle>,
    recorder: &mut HintsRecorder,
) -> HintedPlan {
    hint_outline_impl(outline, metrics, scale, glyph_style, None, Some(recorder))
}

fn hint_outline_impl(
    outline: &mut Outline,
    metrics: &UnscaledStyleMetrics,
    scale: &Scale,
    glyph_style: Option<GlyphStyle>,
    darkening_parameters: Option<[u16; 8]>,
    mut recorder: Option<&mut HintsRecorder>,
) -> HintedPlan {
    let quirks = if recorder.is_some() {
        QuirksMode::Aot
    } else {
        QuirksMode::Jit
    };
    let scaled_metrics = scale_style_metrics(metrics, *scale, quirks);
    let scale = &scaled_metrics.scale;
    let mut axis = Axis::default();
    let hint_top_to_bottom = metrics.style_class().script.hint_top_to_bottom;
    outline.scale(&scaled_metrics.scale);
    let mut hinted_metrics = HintedMetrics {
        x_scale: scale.x_scale,
        ..Default::default()
    };
    let group = metrics.style_class().script.group;
    let mut axes = [const { None }; 2];
    // For default script group, we don't proceed with hinting if we're
    // missing alignment zones. FreeType swaps in a "dummy" hinter here
    // See <https://gitlab.freedesktop.org/freetype/freetype/-/blob/57617782464411201ce7bbc93b086c1b4d7d84a5/src/autofit/afglobal.c#L475>
    if group == ScriptGroup::Default && scaled_metrics.axes[1].blues.is_empty() {
        return HintedPlan {
            hinted_metrics,
            axes,
        };
    }
    for dim in [Dimension::Horizontal, Dimension::Vertical] {
        if (dim == Dimension::Horizontal && scale.flags.contains(ScaleFlags::NO_HORIZONTAL))
            || (dim == Dimension::Vertical && scale.flags.contains(ScaleFlags::NO_VERTICAL))
        {
            continue;
        }
        axis.reset(dim, outline.orientation);
        topo::compute_segments(outline, &mut axis, group);
        topo::link_segments(
            outline,
            &mut axis,
            scaled_metrics.axes[dim].scale,
            group,
            metrics.axes[dim].max_width(),
        );
        topo::compute_edges(
            &mut axis,
            &scaled_metrics.axes[dim],
            hint_top_to_bottom,
            scaled_metrics.scale.y_scale,
            group,
        );
        if dim == Dimension::Vertical {
            if group != ScriptGroup::Default
                || glyph_style
                    .map(|style| !style.is_non_base())
                    .unwrap_or(true)
            {
                topo::compute_blue_edges(
                    &mut axis,
                    scale,
                    &metrics.axes[dim].blues,
                    &scaled_metrics.axes[dim].blues,
                    group,
                );
            }
        } else {
            hinted_metrics.x_scale = scaled_metrics.axes[0].scale;
        }
        edges::hint_edges(
            &mut axis,
            &scaled_metrics.axes[dim],
            group,
            scale,
            hint_top_to_bottom,
            recorder.as_deref_mut(),
        );
        if let Some(parameters) = darkening_parameters {
            darken_linked_edges(&mut axis, parameters);
        }
        outline::align_edge_points(outline, &axis, group, scale);
        outline::align_strong_points(outline, &mut axis, recorder.as_deref_mut());
        outline::align_weak_points(outline, dim);
        if dim == Dimension::Horizontal && axis.edges.len() > 1 {
            let left = axis.edges.first().unwrap();
            let right = axis.edges.last().unwrap();
            hinted_metrics.edge_metrics = Some(EdgeMetrics {
                left_pos: left.pos,
                left_opos: left.opos,
                right_pos: right.pos,
                right_opos: right.opos,
            });
        }
        if recorder.is_some() {
            axes[dim as usize] = Some(axis.clone());
        }
    }
    HintedPlan {
        hinted_metrics,
        axes,
    }
}
