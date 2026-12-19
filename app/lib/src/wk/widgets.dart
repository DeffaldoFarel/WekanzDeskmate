import 'package:material_ui/material_ui.dart';

import 'theme.dart';

/// Components from the Wekanz Design System (shadcn `base-lyra`), ported to
/// Flutter widgets: square corners, 1px hairlines, greyscale, Inter + Geist
/// Mono, 150ms state changes, no shadows.

// ---------------------------------------------------------------- Button

enum WkButtonVariant { primary, outline, secondary, ghost, destructive, link }

enum WkButtonSize { xs, sm, md, lg, iconXs, iconSm, icon, iconLg }

/// Square-cornered 12px medium button in six variants and eight sizes.
///
/// Let *one* [WkButtonVariant.primary] action stand per view; everything else
/// is outline, secondary or ghost. The destructive variant is a tinted fill
/// with destructive text, never a solid red block.
class WkButton extends StatefulWidget {
  const WkButton({
    super.key,
    this.label,
    this.icon,
    this.onPressed,
    this.variant = WkButtonVariant.primary,
    this.size = WkButtonSize.md,
    this.tooltip,
    this.expand = false,
  }) : assert(
         label != null || icon != null,
         'a button needs a label or an icon',
       );

  final String? label;
  final IconData? icon;
  final VoidCallback? onPressed;
  final WkButtonVariant variant;
  final WkButtonSize size;
  final String? tooltip;

  /// Fill the width of the parent (a block button).
  final bool expand;

  @override
  State<WkButton> createState() => _WkButtonState();
}

class _WkButtonState extends State<WkButton> {
  bool get _iconOnly => switch (widget.size) {
    WkButtonSize.iconXs ||
    WkButtonSize.iconSm ||
    WkButtonSize.icon ||
    WkButtonSize.iconLg => true,
    _ => false,
  };

  double get _height => switch (widget.size) {
    WkButtonSize.xs || WkButtonSize.iconXs => 24,
    WkButtonSize.sm || WkButtonSize.iconSm => 28,
    WkButtonSize.md || WkButtonSize.icon => 32,
    WkButtonSize.lg || WkButtonSize.iconLg => 36,
  };

  double get _iconSize => switch (widget.size) {
    WkButtonSize.xs || WkButtonSize.iconXs => 12,
    WkButtonSize.sm || WkButtonSize.iconSm => 14,
    _ => 16,
  };

  double get _padH => switch (widget.size) {
    WkButtonSize.xs || WkButtonSize.iconXs => 8,
    _ => 10,
  };

  @override
  Widget build(BuildContext context) {
    final c = WkColors.of(context);
    final enabled = widget.onPressed != null;

    // Fill, foreground and hairline per variant.
    final (Color fill, Color fg, Color? border) = switch (widget.variant) {
      WkButtonVariant.primary => (c.primary, c.primaryForeground, null),
      WkButtonVariant.outline => (
        c.background,
        c.foreground,
        c.isDark ? c.input : c.border,
      ),
      WkButtonVariant.secondary => (c.secondary, c.secondaryForeground, null),
      WkButtonVariant.ghost => (Colors.transparent, c.foreground, null),
      WkButtonVariant.destructive => (
        WkColors.blend(c.destructive, c.card, c.isDark ? 0.20 : 0.10),
        c.destructive,
        null,
      ),
      WkButtonVariant.link => (Colors.transparent, c.primary, null),
    };

    Widget content = Row(
      mainAxisSize: widget.expand ? MainAxisSize.max : MainAxisSize.min,
      mainAxisAlignment: MainAxisAlignment.center,
      children: [
        if (widget.icon != null) Icon(widget.icon, size: _iconSize, color: fg),
        if (widget.icon != null && widget.label != null)
          SizedBox(width: _iconSize <= 12 ? 4 : 6),
        if (widget.label != null)
          Text(
            widget.label!,
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: WkText.label(c, color: fg),
          ),
      ],
    );

    Widget body = SizedBox(
      height: _height,
      width: _iconOnly ? _height : null,
      child: Padding(
        padding: _iconOnly
            ? EdgeInsets.zero
            : EdgeInsets.symmetric(horizontal: _padH),
        child: Center(
          widthFactor: _iconOnly || widget.expand ? null : 1,
          child: content,
        ),
      ),
    );

    Widget material = Material(
      color: fill,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.zero,
        side: border == null
            ? BorderSide.none
            : BorderSide(color: border, width: 1),
      ),
      child: InkWell(
        onTap: enabled ? widget.onPressed : null,
        hoverColor: switch (widget.variant) {
          WkButtonVariant.primary => Colors.transparent,
          WkButtonVariant.secondary ||
          WkButtonVariant.destructive => c.foreground.withValues(alpha: 0.05),
          WkButtonVariant.link => Colors.transparent,
          _ => c.accent,
        },
        splashColor: Colors.transparent,
        highlightColor: Colors.transparent,
        focusColor: c.ring.withValues(alpha: 0.35),
        child: body,
      ),
    );

    if (widget.expand) {
      material = SizedBox(width: double.infinity, child: material);
    }
    if (!enabled) {
      material = Opacity(opacity: 165 / 255, child: material);
    }
    if (widget.tooltip != null) {
      material = Tooltip(message: widget.tooltip!, child: material);
    }
    if (_iconOnly) {
      material = Semantics(
        button: true,
        enabled: enabled,
        label: widget.tooltip ?? widget.label,
        child: material,
      );
    }
    return MouseRegion(
      cursor: enabled ? SystemMouseCursors.click : SystemMouseCursors.forbidden,
      child: material,
    );
  }
}

// ----------------------------------------------------------------- Input

/// A 32px single-line field with a square 1px `input` border, a visible
/// [label] above it and optional helper / counter line below.
///
/// [obscure] adds the design system's `maskToggle` eye inside the right edge
/// (for passwords); [invalid] paints the destructive border.
class WkInput extends StatefulWidget {
  const WkInput({
    super.key,
    required this.controller,
    required this.label,
    this.hintText,
    this.helper,
    this.obscure = false,
    this.keyboardType,
    this.maxLength,
    this.showCounter = false,
    this.invalid = false,
    this.onSubmitted,
    this.onChanged,
    this.focusNode,
  });

  final TextEditingController controller;
  final String label;
  final String? hintText;
  final String? helper;
  final bool obscure;
  final TextInputType? keyboardType;
  final int? maxLength;
  final bool showCounter;
  final bool invalid;
  final ValueChanged<String>? onSubmitted;
  final ValueChanged<String>? onChanged;
  final FocusNode? focusNode;

  @override
  State<WkInput> createState() => _WkInputState();
}

class _WkInputState extends State<WkInput> {
  FocusNode? _ownNode;
  FocusNode get _focus => widget.focusNode ?? (_ownNode ??= FocusNode());

  late bool _masked;
  bool _focused = false;

  @override
  void initState() {
    super.initState();
    _masked = widget.obscure;
    _focus.addListener(_onFocus);
    widget.controller.addListener(_onText);
  }

  @override
  void dispose() {
    _focus.removeListener(_onFocus);
    widget.controller.removeListener(_onText);
    _ownNode?.dispose();
    super.dispose();
  }

  void _onFocus() {
    if (mounted) setState(() => _focused = _focus.hasFocus);
  }

  void _onText() {
    if (mounted && widget.showCounter) setState(() {});
  }

  @override
  Widget build(BuildContext context) {
    final c = WkColors.of(context);
    final borderColor = widget.invalid
        ? c.destructive
        : (_focused ? c.ring : c.input);
    final thickness = _focused || widget.invalid ? 2.0 : 1.0;
    final side = BorderSide(color: borderColor, width: thickness);
    final outline = OutlineInputBorder(
      borderRadius: BorderRadius.zero,
      borderSide: side,
    );

    final field = TextField(
      controller: widget.controller,
      focusNode: _focus,
      keyboardType: widget.keyboardType,
      obscureText: widget.obscure && _masked,
      maxLength: widget.maxLength,
      onSubmitted: widget.onSubmitted,
      onChanged: widget.onChanged,
      cursorColor: c.foreground,
      style: WkText.label(c)
          .copyWith(fontWeight: FontWeight.w400, fontSize: 13),
      decoration: InputDecoration(
        isDense: true,
        counterText: '',
        hintText: widget.hintText,
        hintStyle: WkText.label(
          c,
          color: c.mutedForeground,
        ).copyWith(fontWeight: FontWeight.w400, fontSize: 13),
        contentPadding: EdgeInsets.fromLTRB(10, 6, widget.obscure ? 36 : 10, 6),
        filled: true,
        fillColor: c.isDark
            ? WkColors.blend(c.foreground, c.background, 0.045)
            : Colors.transparent,
        border: outline,
        enabledBorder: outline,
        focusedBorder: outline,
        disabledBorder: outline,
      ),
    );

    final counter = widget.showCounter && widget.maxLength != null
        ? '${widget.controller.text.length}/${widget.maxLength}'
        : null;

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Text(
          widget.label,
          style: WkText.label(c).copyWith(fontWeight: FontWeight.w400),
        ),
        const SizedBox(height: 8),
        Stack(
          alignment: Alignment.centerRight,
          children: [
            field,
            if (widget.obscure)
              Positioned(
                right: 2,
                child: WkButton(
                  icon: _masked
                      ? Icons.visibility_off_outlined
                      : Icons.visibility_outlined,
                  size: WkButtonSize.iconXs,
                  variant: WkButtonVariant.ghost,
                  tooltip: _masked ? 'Show value' : 'Hide value',
                  onPressed: () => setState(() => _masked = !_masked),
                ),
              ),
          ],
        ),
        if (widget.helper != null || counter != null) ...[
          const SizedBox(height: 6),
          Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Expanded(
                child: widget.helper == null
                    ? const SizedBox.shrink()
                    : Text(
                        widget.helper!,
                        style: WkText.label(
                          c,
                          color: c.mutedForeground,
                        ).copyWith(fontWeight: FontWeight.w400),
                      ),
              ),
              if (counter != null) Text(counter, style: WkText.monoCaption(c)),
            ],
          ),
        ],
      ],
    );
  }
}

// ------------------------------------------------------------------ Card

/// A square container on `card` with a 1px ring of foreground at 10%.
/// `size` default pads 16px, `sm` pads 12px.
class WkCard extends StatelessWidget {
  const WkCard({
    super.key,
    required this.child,
    this.padding = const EdgeInsets.all(16),
  });

  final Widget child;
  final EdgeInsetsGeometry padding;

  @override
  Widget build(BuildContext context) {
    final c = WkColors.of(context);
    return Container(
      padding: padding,
      decoration: BoxDecoration(
        color: c.card,
        border: Border.all(color: c.cardRing, width: 1),
      ),
      child: child,
    );
  }
}

// ---------------------------------------------------------- SectionLabel

/// A small heading in mono caps that names a group of controls: CREDENTIALS,
/// RECENT HOSTS. Pass sentence case; it is shown uppercase.
class WkSectionLabel extends StatelessWidget {
  const WkSectionLabel(this.text, {super.key, this.action});

  final String text;
  final Widget? action;

  @override
  Widget build(BuildContext context) {
    final c = WkColors.of(context);
    return Row(
      children: [
        Expanded(
          child: Text(
            text.toUpperCase(),
            style: WkText.monoCaption(c),
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
          ),
        ),
        ?action,
      ],
    );
  }
}

// ----------------------------------------------------------------- Badge

enum WkBadgeTone { primary, secondary, destructive, outline }

/// A 20px square label for a status, count or category: 12px medium text,
/// 8px side padding, one or two words in sentence case.
class WkBadge extends StatelessWidget {
  const WkBadge(this.text, {super.key, this.tone = WkBadgeTone.secondary});

  final String text;
  final WkBadgeTone tone;

  @override
  Widget build(BuildContext context) {
    final c = WkColors.of(context);
    final (Color fill, Color fg, Color? border) = switch (tone) {
      WkBadgeTone.primary => (c.primary, c.primaryForeground, null),
      WkBadgeTone.secondary => (c.secondary, c.secondaryForeground, null),
      WkBadgeTone.destructive => (
        WkColors.blend(c.destructive, c.card, c.isDark ? 0.20 : 0.10),
        c.destructive,
        null,
      ),
      WkBadgeTone.outline => (Colors.transparent, c.foreground, c.border),
    };
    return Container(
      height: 20,
      padding: const EdgeInsets.symmetric(horizontal: 8),
      alignment: Alignment.center,
      decoration: BoxDecoration(
        color: fill,
        border: border == null ? null : Border.all(color: border, width: 1),
      ),
      child: Text(
        text,
        maxLines: 1,
        style: WkText.label(c, color: fg).copyWith(height: 1),
      ),
    );
  }
}

// ----------------------------------------------------------------- Alert

enum WkAlertTone { info, error }

/// A message inside the page (not floating): a square 1px border box on
/// `card`, 12px text, 10×12 padding, a 16px icon in the left column.
class WkAlert extends StatelessWidget {
  const WkAlert({
    super.key,
    required this.message,
    this.tone = WkAlertTone.info,
    this.title,
  });

  final String message;
  final WkAlertTone tone;
  final String? title;

  @override
  Widget build(BuildContext context) {
    final c = WkColors.of(context);
    final isError = tone == WkAlertTone.error;
    final fg = isError ? c.destructive : c.foreground;
    return Semantics(
      liveRegion: true,
      child: Container(
        width: double.infinity,
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 10),
        decoration: BoxDecoration(
          color: c.card,
          border: Border.all(color: c.border, width: 1),
        ),
        child: Row(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Icon(
              isError ? Icons.error_outline : Icons.info_outline,
              size: 16,
              color: fg,
            ),
            const SizedBox(width: 10),
            Expanded(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  if (title != null)
                    Text(title!, style: WkText.label(c, color: fg)),
                  Text(
                    message,
                    style: WkText.label(c, color: fg).copyWith(
                      fontWeight: FontWeight.w400,
                      height: 1.45,
                      color: isError ? fg.withValues(alpha: 0.95) : fg,
                    ),
                  ),
                ],
              ),
            ),
          ],
        ),
      ),
    );
  }
}

// ------------------------------------------------------------- StatusBar

enum WkStatusTone { idle, active, error }

/// A 28px strip at the foot of a view: a state dot and a message on the
/// left, small mono items on the right. Tone idle = muted dot, active =
/// primary dot, error = destructive dot. Show the state in words too.
class WkStatusBar extends StatelessWidget {
  const WkStatusBar({
    super.key,
    required this.message,
    this.tone = WkStatusTone.idle,
    this.end,
  });

  final String message;
  final WkStatusTone tone;
  final String? end;

  @override
  Widget build(BuildContext context) {
    final c = WkColors.of(context);
    final dot = switch (tone) {
      WkStatusTone.idle => c.mutedForeground,
      WkStatusTone.active => c.primary,
      WkStatusTone.error => c.destructive,
    };
    return Container(
      height: 28,
      decoration: BoxDecoration(
        color: c.card,
        border: Border(top: BorderSide(color: c.border, width: 1)),
      ),
      padding: const EdgeInsets.symmetric(horizontal: 12),
      child: Row(
        children: [
          Container(width: 6, height: 6, color: dot),
          const SizedBox(width: 8),
          Expanded(
            child: Text(
              message,
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
              style: WkText.label(c).copyWith(fontWeight: FontWeight.w400),
            ),
          ),
          if (end != null && end!.isNotEmpty) ...[
            const SizedBox(width: 8),
            Text(end!, style: WkText.monoCaption(c), maxLines: 1),
          ],
        ],
      ),
    );
  }
}

// ------------------------------------------------------------- Separator

/// A 1px horizontal rule in `border`.
class WkSeparator extends StatelessWidget {
  const WkSeparator({super.key});

  @override
  Widget build(BuildContext context) {
    return Container(height: 1, color: WkColors.of(context).border);
  }
}
