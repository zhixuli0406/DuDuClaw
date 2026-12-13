import { useId } from 'react';

const colors = ['#90c7ac', '#f2b87d', '#95bcde', '#eaa599', '#c4abdf', '#9dcaca'];
function Fern({ x, y }: { x: number; y: number }) {
  return (
    <g transform={`translate(${x} ${y})`} stroke="#316555" strokeWidth="2">
      <path
        fill="#75b98b"
        d="M0 4Q-26 -2 -19 -21Q-6 -22 0 -7Q-8 -34 4 -37Q18 -24 8 -10Q22 -25 25 -14Q24 -1 0 4"
      />
      <path d="M1 7L-11 -12M2 5L4 -25M4 5L16 -9" fill="none" />
      <path d="M-11 1H17L13 21H-7Z" fill="#dd8962" stroke="#794d42" />
      <rect x="-13" y="-1" width="32" height="7" rx="3" fill="#ffc186" stroke="#794d42" />
    </g>
  );
}
export function Wall({ index }: { index: number }) {
  const color = colors[index % colors.length];
  const id = useId();
  return (
    <svg width="100%" height="95" viewBox="0 0 320 95" preserveAspectRatio="none" aria-hidden="true">
      <defs>
        <pattern id={id} width="12" height="12" patternUnits="userSpaceOnUse">
          <path d="M0 0V12" stroke="#fff" opacity=".3" strokeWidth="3" />
        </pattern>
      </defs>
      <rect x="4" y="12" width="312" height="68" rx="8" fill="#825d46" opacity=".18" />
      <rect x="4" y="6" width="312" height="66" rx="6" fill={color} stroke="#725442" strokeWidth="2" />
      <rect x="6" y="9" width="308" height="58" fill={`url(#${id})`} />
      <path d="M7 66H313" stroke="#9f6e4f" strokeWidth="8" />
      <path d="M7 63H313" stroke="#fee2ac" strokeWidth="3" />
      <g stroke="#845f4e" strokeWidth="2">
        <rect x="170" y="13" width="88" height="45" rx="4" fill="#fffae7" />
        <path d="M175 18H253V53H175Z" fill="#afe0ee" stroke="none" />
        <path d="M175 42Q183 33 193 37Q204 21 215 39Q225 31 242 44V50H175Z" fill="white" stroke="none" />
        <path d="M175 51Q193 42 226 47Q236 41 253 43V53H175Z" fill="#71b995" stroke="none" />
        <path d="M214 16V55M173 35H255" stroke="#fff9e6" strokeWidth="5" />
        <rect x="166" y="55" width="96" height="6" rx="2" fill="#ffe5b2" />
        {index % 2 === 0 ? (
          <>
            <circle cx="288" cy="32" r="15" fill="#fff6dd" />
            <path d="M288 22V32L296 36" fill="none" strokeLinecap="round" />
          </>
        ) : (
          <>
            <rect x="271" y="19" width="31" height="35" fill="#fff9da" />
            <circle cx="292" cy="29" r="5" fill="#fc915b" stroke="none" />
            <path d="M274 50L283 33L298 50" fill="#6b9984" stroke="none" />
          </>
        )}
      </g>
      <g fill="#fff5cd">
        <path d="M23 49h21v9H23Z" />
        <path d="M48 55h50v3H48Z" opacity=".65" />
      </g>
      <Fern x={index % 2 ? 25 : 289} y={69} />
    </svg>
  );
}

export function Desk({ active, index }: { active: boolean; index: number }) {
  return (
    <svg viewBox="0 0 100 70" width="100" height="70" aria-hidden="true">
      <ellipse cx="50" cy="59" rx="45" ry="8" fill="#784a29" opacity=".21" />
      <g stroke="#6a483c" strokeWidth="2" strokeLinejoin="round">
        <path d="M9 38H90V59H83V48H17V59H9Z" fill="#ad6b4b" />
        <rect x="4" y="30" width="92" height="15" rx="4" fill="#bf8055" />
        <path d="M10 20H90L96 35H4Z" fill="#ffdf9b" />
        <path d="M35 28H65L61 32H39Z" fill="#afada8" />
        <rect x="27" y="1" width="46" height="26" rx="4" fill="#41465b" />
        <rect
          x="31"
          y="5"
          width="38"
          height="18"
          rx="2"
          fill={active ? '#b5f3df' : '#979dbb'}
          stroke="none"
        />
        <path d="M36 10h16m-16 4h25m-25 4h12" fill="none" stroke={active ? '#428276' : '#d5e2ef'} />
        <rect x="77" y="18" width="10" height="12" rx="3" fill={colors[index % 6]} />
        <path d="M87 21q8 1 0 7M14 27l9 -1m-9 4l10 -1" fill="none" />
      </g>
    </svg>
  );
}
