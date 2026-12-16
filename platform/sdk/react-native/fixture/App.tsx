import React,{useEffect,useState} from 'react';
import {SafeAreaView,ScrollView,Text,Button,View} from 'react-native';
import {createNavigationContainerRef,createNavigatorFactory,NavigationContainer,useNavigationBuilder} from '@react-navigation/native';
import {StackRouter} from '@react-navigation/routers';
import {animationFrames,connect,fetchMetadata,hermesRejections,navigation,uiTiming,type ArtemisRUM,type HermesRejectionRuntime} from '@artemis/rum-react-native';

type Runtime=typeof globalThis&{HermesInternal?:HermesRejectionRuntime;nativeFabricUIManager?:unknown};
const navigationRef=createNavigationContainerRef<{Home:undefined;Details:undefined}>();
function FixtureNavigator(props:Parameters<typeof useNavigationBuilder>[1]){
 const{state,descriptors,NavigationContent}=useNavigationBuilder(StackRouter,props);
 return <NavigationContent>{state.routes.map((route,index)=><View key={route.key} style={{display:index===state.index?'flex':'none'}}>{descriptors[route.key].render()}</View>)}</NavigationContent>;
}
const Stack=createNavigatorFactory(FixtureNavigator)();
export default function App({backendURL}:{backendURL?:string}){
 const[ready,setReady]=useState(false);
 return <NavigationContainer ref={navigationRef} onReady={()=>setReady(true)}><Stack.Navigator><Stack.Screen name="Home">{()=> <Fixture ready={ready} backendURL={backendURL}/>}</Stack.Screen><Stack.Screen name="Details">{()=> <Text>Details</Text>}</Stack.Screen></Stack.Navigator></NavigationContainer>;
}
function Fixture({ready,backendURL}:{ready:boolean;backendURL?:string}){
 const[status,setStatus]=useState('Starting native RUM fixture');
 const[rum,setRum]=useState<ArtemisRUM>();
 useEffect(()=>{if(!ready)return;let active=true;void(async()=>{
  try{
   const runtime=globalThis as Runtime;
   if(!runtime.HermesInternal||!runtime.nativeFabricUIManager)throw Error('Hermes/Fabric missing');
   const client=await connect();setRum(client);
   await client.setConsent(false);
   if(await client.screen('Home'))throw Error('Default consent failure');
   await client.setConsent(true);
   if(!await client.screen('Home')||!await client.action('tap')||!await client.error('handled_error')||!await uiTiming(client,'timing',16))throw Error('Native capture rejected');
   if(await client.error('SECRET_CANARY_person@example.invalid'))throw Error('Privacy gate failure');
   navigation(client,navigationRef);
   navigationRef.navigate('Details');
   for(let attempt=0;attempt<120&&(await client.nativeStats()).queued<6;attempt++)await new Promise<void>(resolve=>setTimeout(resolve,16));
   if((await client.nativeStats()).queued!==6)throw Error('React Navigation runtime failure');
   hermesRejections(client,runtime.HermesInternal,{allRejections:false,onUnhandled:()=>{}},'unhandled_rejection');
   void Promise.reject('SECRET_CANARY_rejection_person@example.invalid');
   for(let attempt=0;attempt<120&&(await client.nativeStats()).queued<7;attempt++)await new Promise<void>(resolve=>setTimeout(resolve,50));
   if((await client.nativeStats()).queued!==7)throw Error('Hermes release rejection tracker failure');
   const stopFrames=animationFrames(client,runtime,'timing',2);
   for(let attempt=0;attempt<120&&(await client.nativeStats()).queued<8;attempt++)await new Promise<void>(resolve=>setTimeout(resolve,16));
   stopFrames();
   const stats=await client.nativeStats();
   if(stats.queued<8)throw Error('Automatic callback interval capture missing');
   if(backendURL){const response=await fetchMetadata(client,fetch,()=>'/orders/{id}')(backendURL);if(response.status!==200)throw Error('Native traced JS fetch failed');}
   await client.flush();await client.flush();await client.flush();
   const sentBeforeReset=(await client.nativeStats()).sent;
   const lease=client.captureLease();await client.resetAccount();
   if(await client.action('tap',lease))throw Error('Account lease failure');
   await client.setConsent(false);
   if((await client.nativeStats()).queued!==0)throw Error('Native revoke queue failure');
   const result={platform:'react_native',hermes:true,fabric:true,reactNavigation:true,hermesRejections:true,jsAnimationFrames:true,queuedBeforeReset:stats.queued,sentBeforeReset,consentRevoked:true};
   console.log('ARTEMIS_RN_FIXTURE '+JSON.stringify(result));
   if(active)setStatus('PASS '+JSON.stringify(result));
  }catch{console.log('ARTEMIS_RN_FIXTURE_FAIL');if(active)setStatus('FAIL: native RUM fixture');}
 })();return()=>{active=false;};},[ready]);
 return <SafeAreaView><ScrollView contentContainerStyle={{padding:24,gap:16}}>
  <Text accessibilityLabel="fixture-status">{status}</Text>
  <Text>SECRET_CANARY_visible_person@example.invalid</Text>
  <Button title="Grant RUM consent" onPress={()=>{void rum?.setConsent(true);}}/>
  <Button title="Record action" onPress={()=>{void rum?.action('tap');}}/>
  <Button title="Revoke RUM consent" onPress={()=>{void rum?.setConsent(false);}}/>
 </ScrollView></SafeAreaView>;
}
