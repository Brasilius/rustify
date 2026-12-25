# system integration and crash proofing

acceptance criteria
-[x] System media keys integration 
-[x] System Logging and Long Duration Crash Testing
-[x] TUI "interaction" box


## System media keys integration
As it currently stands the TUI is not responsive to foward, pause or backwards media keys on standard consumer keyboards irrespective of the system rustify is running on - acceptance criteria is implementation of the needed structure to allow for media keys to manipulate rustify state
## logging and long duration crashing testing
Users report a long duration crash in which the user does the following flow of events
- opens program
- listens to music
- after a set amount of time (unmeasured as to how long) the songs begin to buffer mid-play in which the song plays for a moment, and then stops. 
- During this event, any manipulation of where you are in the track results in the overarching rustify system crashing

acceptance criteria
- implement logging and test a resolution to this problem. 
## Interaction Box on TUI
- users currently have no method of interacting with songs (like adding them to a play list or whatever else) - I would like to add a broader hotkey (ideally on homerow right side) for broader interactions for things like creating playlists, adding songs to playlists or whatever else. It does not need to be too deep, however the goal is the essentials right. 
- acceptance criteria is a tui box popup which allows the user to do these things
