/** What a page hands to Investigate: the service, a title and the context that led there. */
export interface ObservedIncident { service: string; title: string; detail: string; issueType?: string }
