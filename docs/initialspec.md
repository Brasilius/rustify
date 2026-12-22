# initial spec

rustify is a terminal based spotify player (TUI) intended for use with terminals like Kitty and Ghostty thanks to their image support etc. 

the following are the acceptance criteria for an initial build
-[ ]Login method
-[ ]UI
-[ ]Tech Stack
-[ ]Code specifics 

## Login Method
The user should ideally log in a similar method as ncspot - where the user opens a link to spotify online, which allows them to authorize on the client. Anything that messes with API keys normally leads to user dis-satisifcation and creates an increased error vector for configuration.

## UI
UI should be very clean and minimal, with a window on the right side showing the songs cover art, and bento box layout for the rest of the UI on the left side such as playlists (liked songs, specific playlists etc), and other typical spotify UI elements. We are going to forgo various features since i feel they are un-needed such as audiobooks and podcasts, as well as videos, we are keeping it exclusive to music - we should also have a hot key to swap between lossless, high, medium and low audio settings.
state machine
-[ ] user types in rustify into terminal
-[ ] animated splash screen with dynamic elements and the word rustify pop up on terminal screen - any key press skips it
-[ ] UI is now open
-[ ] control c or q kill the TUI and any background processes associated with it. 

## Tech Stack
- ratatui
- any other rust library that allows for us to configure this


After going through all this, repeat back what i am asking for in your own words, and then go for a beta implementation
