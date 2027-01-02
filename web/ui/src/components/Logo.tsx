import icon from "../../../../assets/icon.svg";

export function Logo({ size = 28 }: { size?: number }) {
  return <img className="logo" src={icon} width={size} height={size} alt="" draggable={false} />;
}
