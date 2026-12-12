import type { AgentOutfit } from '@/lib/outfit';
import type { CharacterPose } from './poses';

const ink = '#293448',
  cream = '#fff6dc',
  gold = '#ffbc45',
  red = '#f56955',
  sky = '#91deeb';
const animals = ['cat', 'rabbit', 'fox', 'bear', 'panda', 'otter', 'dog', 'tiger'] as const;
export function speciesFor(id: string) {
  let n = 17;
  for (const char of id) n = Math.imul(n, 31) + char.codePointAt(0)!;
  return animals[(n >>> 0) % animals.length];
}

function Hat({ item, color }: { item: string; color: string }) {
  switch (item) {
    case 'cap':
      return (
        <>
          <path d="M30 22Q31 3 51 5Q68 5 68 19L76 23Q62 27 53 21Z" fill={color} />
          <path d="M34 21L57 17L68 19" fill="none" />
          <path d="M44 11h6v5h-6z" fill={cream} />
        </>
      );
    case 'tophat':
      return (
        <>
          <path d="M35 18L32 1H64L61 18" fill={ink} />
          <path d="M34 12H62V18H34Z" fill={red} />
          <rect x="25" y="17" width="47" height="6" rx="3" fill="#546589" />
        </>
      );
    case 'beret':
      return (
        <g transform="rotate(-11 48 15)">
          <path d="M48 10L52 2" strokeWidth="5" />
          <path d="M31 22C11 8 67 -5 70 12Q72 18 64 21Z" fill={red} />
          <path d="M36 13l8 -3" stroke={cream} />
        </g>
      );
    case 'crown':
      return (
        <>
          <path d="M32 23L25 6L41 13L49 1L56 13L72 6L65 23Z" fill={gold} />
          <path d="M48 10l4 5 -4 4 -4 -4z" fill={red} />
        </>
      );
    case 'beanie':
      return (
        <>
          <path d="M26 21Q29 5 48 5T70 21" fill={sky} />
          <circle cx="48" cy="4" r="5" fill={cream} />
          <rect x="24" y="16" width="48" height="9" rx="4" fill="#5795cf" />
          <path d="M33 19v4m10 -4v4m10 -4v4m10 -4v4" stroke={sky} />
        </>
      );
    case 'helmet':
      return (
        <>
          <path d="M25 21Q28 3 48 4T71 21Z" fill={gold} />
          <rect x="44" y="2" width="8" height="18" rx="3" fill="#ffe594" />
          <rect x="20" y="18" width="56" height="6" rx="3" fill={gold} />
        </>
      );
    default:
      return null;
  }
}

function Eyewear({ item }: { item: string }) {
  switch (item) {
    case 'glasses':
      return (
        <g fill="none" strokeWidth="3">
          <circle cx="32" cy="46" r="11" />
          <circle cx="64" cy="46" r="11" />
          <path d="M43 45Q48 41 53 45" />
        </g>
      );
    case 'sunglasses':
      return (
        <>
          <path d="M18 41H78L73 53Q59 62 53 45H43Q37 61 23 53Z" fill={ink} />
          <path d="M30 44l-5 5m37 -5l-5 5" stroke={sky} />
        </>
      );
    case 'monocle':
      return (
        <>
          <path d="M74 49Q88 70 70 78" fill="none" stroke={gold} />
          <circle cx="64" cy="46" r="11" fill="#ffffff30" stroke={gold} strokeWidth="4" />
        </>
      );
    case 'mask':
      return (
        <>
          <path d="M25 54L48 50L71 54L66 65Q48 78 30 65Z" fill={sky} />
          <path d="M38 58h20m-17 5h14" stroke={cream} />
        </>
      );
    default:
      return null;
  }
}

function Accent({ item }: { item: string }) {
  switch (item) {
    case 'antenna':
      return (
        <>
          <path d="M72 30L83 10" />
          <path d="M82 0L86 7L94 9L87 14L85 22L79 16L71 17L75 9Z" fill={gold} />
        </>
      );
    case 'bow':
      return (
        <>
          <path d="M22 25Q1 7 7 33L22 29Q44 37 35 15Z" fill={red} />
          <circle cx="22" cy="26" r="5" fill={gold} />
        </>
      );
    case 'flower':
      return (
        <g transform="translate(77 24)">
          {[0, 72, 144, 216, 288].map((a) => (
            <ellipse key={a} transform={`rotate(${a})`} cy="-7" rx="5" ry="7" fill={cream} />
          ))}
          <circle r="5" fill={gold} />
        </g>
      );
    case 'halo':
      return <ellipse cx="48" cy="3" rx="27" ry="6" fill="none" stroke={gold} strokeWidth="4" />;
    case 'scarf':
      return (
        <>
          <path d="M63 63l16 13 -12 7 -12 -15" fill={red} />
          <path d="M22 61Q48 70 74 61L69 71Q48 78 27 71Z" fill={red} />
          <path d="M34 66l1 6m6 -5l1 6" stroke={cream} />
        </>
      );
    case 'badge':
      return (
        <>
          <path d="M60 68l-4 14 8 -3 5 4 2 -16" fill={red} />
          <circle cx="65" cy="67" r="8" fill={gold} />
          <path d="M61 67l3 3 5 -6" fill="none" />
        </>
      );
    default:
      return null;
  }
}

function Shirt({ item }: { item: string }) {
  switch (item) {
    case 'tie':
      return <path d="M42 66H54L51 72L54 83L48 87L42 83L45 72Z" fill={red} />;
    case 'bowtie':
      return (
        <>
          <path d="M48 72L36 66V78L48 74L60 78V66Z" fill={red} />
          <circle cx="48" cy="72" r="4" fill={gold} />
        </>
      );
    case 'suit':
      return (
        <>
          <path d="M30 65H66L70 88H26Z" fill="#4763a0" />
          <path d="M34 66L48 84L62 66" fill={cream} />
          <path d="M42 68l6 9 6 -9" fill={red} />
        </>
      );
    case 'apron':
      return (
        <>
          <path d="M34 66H62L66 89H30Z" fill={cream} />
          <path d="M39 77h18v7H39Z" fill="#64bea3" />
        </>
      );
    case 'sash':
      return <path d="M30 71L35 63L68 81L63 89Z" fill={gold} />;
    default:
      return null;
  }
}
function Tool({ item }: { item: string }) {
  switch (item) {
    case 'coffee':
      return (
        <>
          <path d="M82 71q13 -3 4 8h-5" fill="none" />
          <path d="M67 67H85L82 84H70Z" fill={cream} />
          <rect x="65" y="65" width="22" height="5" rx="2" fill={red} />
          <circle cx="76" cy="76" r="3" fill={gold} />
        </>
      );
    case 'briefcase':
      return (
        <>
          <rect x="70" y="68" width="10" height="8" rx="2" fill="none" />
          <rect x="61" y="73" width="28" height="17" rx="4" fill="#bc7553" />
          <path d="M62 79h26m-14 -2v5" />
        </>
      );
    case 'wrench':
      return <path d="M62 83L75 66Q73 56 83 56L81 63L86 66L92 60Q95 72 82 71L68 89Z" fill="#a6c7dd" />;
    case 'clipboard':
      return (
        <>
          <rect x="65" y="62" width="21" height="26" rx="3" fill={cream} />
          <rect x="70" y="60" width="11" height="6" rx="2" fill={red} />
          <path d="M70 72h11m-11 6h8" />
        </>
      );
    case 'phone':
      return (
        <>
          <rect x="68" y="60" width="15" height="24" rx="4" fill={ink} />
          <rect x="70" y="63" width="11" height="15" rx="1" fill={sky} />
          <circle cx="75" cy="81" r="1" fill={cream} />
        </>
      );
    default:
      return null;
  }
}

type Props = {
  id: string;
  fit: AgentOutfit;
  full: boolean;
  color: string;
  pose: CharacterPose;
  blink: boolean;
  delay: number;
};
export function Animal({ id, fit, full, color, pose, blink, delay }: Props) {
  const kind = speciesFor(id);
  const panda = kind === 'panda',
    dog = kind === 'dog',
    tiger = kind === 'tiger',
    rabbit = kind === 'rabbit';
  const fur = panda
    ? '#fffdfa'
    : kind === 'fox'
      ? '#f69750'
      : tiger
        ? '#ffbf55'
        : kind === 'otter'
          ? '#bd8561'
          : kind === 'bear'
            ? '#dc9463'
            : rabbit
              ? '#fff0e9'
              : dog
                ? '#ffd697'
                : color;
  const dark = panda ? '#374256' : dog ? '#965636' : fur;
  const shoe = { boots: '#985637', skates: sky, sneakers: red }[fit.feet] ?? dark;
  const sleep = pose === 'sleeping',
    happy = pose === 'celebrating' || pose === 'waving';
  return (
    <g data-animal={kind} stroke={ink} strokeWidth="2.6" strokeLinejoin="round" strokeLinecap="round">
      {full && (
        <>
          {[-1, 1].map((side) => (
            <g key={side} className={side === 1 ? 'animal-right' : 'animal-left'}>
              <rect
                x={side === 1 ? 50 : 26}
                y={fit.feet === 'boots' ? 81 : 85}
                width="20"
                height={fit.feet === 'boots' ? 15 : 11}
                rx="5"
                fill={shoe}
              />
              {fit.feet === 'sneakers' && (
                <path d={side === 1 ? 'M53 92h14' : 'M29 92h14'} stroke={cream} />
              )}
              {fit.feet === 'skates' && <path d={side === 1 ? 'M52 99h18' : 'M26 99h18'} />}
            </g>
          ))}
          <path d="M26 87Q25 54 48 55Q71 54 70 87Q52 93 26 87Z" fill={color} />
          <Shirt item={fit.body} />
          <g className="animal-paw" transform={pose === 'waving' ? 'rotate(94 27 68)' : undefined}>
            <rect x="16" y="63" width="15" height="21" rx="8" fill={dark} />
          </g>
          <rect x="65" y="63" width="15" height="21" rx="8" fill={dark} />
          <Tool item={fit.hands} />
        </>
      )}
      <g className="animal-head">
        {[false, true].map((right) => (
          <g key={String(right)} transform={right ? 'translate(96 0) scale(-1 1)' : undefined}>
            {rabbit ? (
              <>
                <path d="M22 33C-2 -8 20 -13 34 23" fill={fur} />
                <path d="M17 7L26 23" stroke="#f49eaa" strokeWidth="5" />
              </>
            ) : kind === 'cat' || kind === 'fox' ? (
              <>
                <path d="M12 38L9 9Q10 2 16 5L39 22" fill={fur} />
                <path d="M17 27L16 14L29 23" fill="#ffb4a8" stroke="none" />
              </>
            ) : dog ? (
              <path d="M31 18Q2 8 3 42Q7 59 22 44Z" fill={dark} />
            ) : (
              <>
                <circle cx="20" cy="22" r={kind === 'otter' ? 10 : 14} fill={dark} />
                <circle cx="20" cy="22" r="7" stroke="none" fill={panda ? ink : '#ffb09a'} />
              </>
            )}
          </g>
        ))}
        <path d="M10 46Q8 15 48 15Q88 15 86 46C89 78 7 78 10 46Z" fill={fur} />
        {kind === 'cat' && <path d="M7 51l11 2M6 59l12 -2M89 51l-11 2M90 59l-12 -2" strokeWidth="2" />}
        {kind === 'otter' && (
          <path d="M21 52Q47 43 75 52Q74 68 48 68Q20 68 21 52" stroke="none" fill={cream} />
        )}
        {tiger && (
          <path
            d="M48 17v10m-13 -8l2 6m24 -6l-2 6M12 40l7 2m-7 8l6 -1m66 -9l-7 2m7 8l-6 -1"
            strokeWidth="4"
          />
        )}
        {kind === 'fox' && (
          <path d="M12 46Q31 48 48 57Q65 48 84 46C84 74 12 74 12 46" fill={cream} stroke="none" />
        )}
        {dog && <ellipse cx="32" cy="41" rx="14" ry="15" fill={dark} stroke="none" />}
        {panda &&
          [32, 64].map((x) => <ellipse key={x} cx={x} cy="44" rx="12" ry="13" fill={dark} stroke="none" />)}
        <ellipse cx="48" cy="54" rx="14" ry="10" fill="#fff9e8" stroke="none" />
        {[32, 64].map((x) => (
          <g key={x}>
            <ellipse cx={x === 32 ? 23 : 73} cy="53" rx="6" ry="3" fill="#ff908b" stroke="none" />
            <g
              className={blink ? 'character-eyes' : undefined}
              style={{ animationDelay: '-' + delay + 'ms' }}
            >
              {sleep || happy ? (
                <path
                  d={`M${x - 5} 44q5 ${sleep ? 6 : -7} 10 0`}
                  stroke={panda ? cream : ink}
                  fill="none"
                  strokeWidth="3.6"
                />
              ) : (
                <>
                  <ellipse
                    cx={x}
                    cy="44"
                    rx="4"
                    ry="5.7"
                    fill="#172133"
                    stroke={panda ? cream : ink}
                    strokeWidth="1.2"
                  />
                  <circle cx={x - 1} cy="42" r="1.6" stroke="none" fill="#fff" />
                </>
              )}
            </g>
          </g>
        ))}
        <path d="M44 49Q48 47 52 49L48 52Z" fill={ink} />
        <path
          d={pose === 'blocked' ? 'M43 58q5 -6 10 0' : 'M48 52q-2 7 -7 3M48 52q2 7 7 3'}
          fill="none"
          strokeWidth="2.2"
        />
        <Eyewear item={fit.head} />
        <Hat item={fit.hat} color={color} />
        <Accent item={fit.accessory} />
      </g>
    </g>
  );
}
