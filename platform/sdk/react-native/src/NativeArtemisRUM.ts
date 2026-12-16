import type {TurboModule} from 'react-native';
import {TurboModuleRegistry} from 'react-native';

export interface Spec extends TurboModule {
  state(): Promise<string>;
  consent(enabled: boolean): Promise<string>;
  resetAccount(): Promise<string>;
  capture(lease: string, kind: string, label: string, keys: ReadonlyArray<string>, values: ReadonlyArray<number>): Promise<boolean>;
  flush(): Promise<boolean>;
  stats(): Promise<string>;
}
export default TurboModuleRegistry.getEnforcing<Spec>('NativeArtemisRUM');
