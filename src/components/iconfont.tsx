import React from 'react';
import Icon from '@ant-design/icons';
import paths from '../assets/panel-icons.json';

// Original Qinglong glyphs from font_3354854_lc939gab1iq, in a 1024-unit viewBox.
type PanelIconProps = Omit<
  React.ComponentPropsWithoutRef<typeof Icon>,
  'type' | 'children'
> & {
  type: keyof typeof paths;
};

const IconFont = React.forwardRef<HTMLSpanElement, PanelIconProps>(
  ({ type, ...props }, ref) => (
    <Icon ref={ref} {...props} viewBox="0 0 1024 1024" data-ql-icon={type}>
      {paths[type].map((d) => (
        <path key={d} d={d} />
      ))}
    </Icon>
  ),
);

export default IconFont;
