// Component names shared by Git pathspecs, private snapshots and local revision checks.
// This list uses literal names and leading or trailing wildcards only.
export const privateNames = [
  'node_modules',
  '.venv',
  '.fast',
  '.env',
  '.env.*',
  '.npmrc',
  '.pypirc',
  '.netrc',
  '_netrc',
  '.htpasswd',
  '.dockercfg',
  '.aws',
  '.ssh',
  '.kube',
  '.gnupg',
  '.git-credentials',
  '.envrc',
  'id_rsa',
  'id_dsa',
  'id_ecdsa',
  'id_ecdsa_sk',
  'id_ed25519_sk',
  'id_ed25519',
  '*.pem',
  '*.key',
  '*.p12',
  '*.pfx',
  '*.ppk',
  '*.jks',
  '*.keystore',
  '*.kdbx',
  '*.tfstate',
  '*.tfstate.backup',
];

const names = new Set(privateNames.filter((name) => !name.includes('*')));
const suffixes = privateNames.filter((name) => name.startsWith('*')).map((name) => name.slice(1));
const prefixes = privateNames.filter((name) => name.endsWith('*')).map((name) => name.slice(0, -1));

export function privateComponent(part: string) {
  const name = part.toLowerCase();
  return (
    names.has(name) || prefixes.some((p) => name.startsWith(p)) || suffixes.some((s) => name.endsWith(s))
  );
}
