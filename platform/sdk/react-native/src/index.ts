import NativeArtemisRUM from './NativeArtemisRUM';
import {ArtemisRUM} from './client';
export * from './client';
export * from './adapters';
/** Connects to the app's preinstalled authoritative native client; never creates another uploader. */
export function connect():Promise<ArtemisRUM>{return ArtemisRUM.connect(NativeArtemisRUM);}
